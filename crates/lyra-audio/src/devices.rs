//! Read-only discovery of PipeWire sinks, shared by listing and playback.

use crate::{Error, Result};
use pipewire as pw;
use pw::{
    device::{Device, DeviceListener},
    loop_::Timeout,
    metadata::{Metadata, MetadataListener},
    node::{Node, NodeListener},
    registry::GlobalObject,
    spa::{
        param::ParamType,
        pod::{Pod, Value, ValueArray, deserialize::PodDeserializer},
        utils::Id,
    },
    types::ObjectType,
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(3);

/// What a sink plays through, for its icon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    #[default]
    Speaker,
    Headphones,
    /// HDMI or DisplayPort: a monitor or TV.
    Display,
    Usb,
    Bluetooth,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputDevice {
    /// Pass this as [`crate::Output::target`].
    pub node_name: String,
    /// Short human-readable name: "Built-in Speaker", "HDMI / DisplayPort 1", a USB or
    /// Bluetooth product name.
    pub description: String,
    /// The session manager's current default sink.
    pub is_default: bool,
    pub kind: DeviceKind,
    /// False when the sound card reports nothing plugged into the sink's port, such as an
    /// HDMI output with no display. A stream sent there never plays.
    pub available: bool,
    /// Number of audio channels advertised by the sink (2 for stereo, 6 for 5.1, 8 for 7.1).
    pub channels: u8,
    /// True when a 5.1 sink labels its surround pair `RL`/`RR` instead of `SL`/`SR`.
    pub surround_rear_51: bool,
}

/// The node and card properties a sink's name, kind and availability come from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SinkProps {
    serial: Option<String>,
    node_name: String,
    description: String,
    nick: Option<String>,
    /// The port, e.g. "Speaker" or "HDMI / DisplayPort 3 Output".
    profile_description: Option<String>,
    /// The card's registry id, and the sink's index among the card's routes' devices.
    device_id: Option<u32>,
    profile_device: Option<i32>,
    bus: Option<String>,
    api: Option<String>,
    form_factor: Option<String>,
    channels: Option<u8>,
    position: Option<String>,
}

/// Card properties sinks inherit when their own node lacks them.
#[derive(Clone, Debug, Default)]
struct CardProps {
    description: Option<String>,
    bus: Option<String>,
    api: Option<String>,
    form_factor: Option<String>,
}

#[derive(Default)]
pub(super) struct Found {
    /// By registry id, in announcement order. Filled from the registry, then from each
    /// node's full info: the registry leaves out the port and bus.
    sinks: RefCell<Vec<(u32, SinkProps)>>,
    nodes: RefCell<HashMap<u32, (Node, NodeListener)>>,
    cards: RefCell<HashMap<u32, CardProps>>,
    ports: RefCell<Ports>,
    playing: Cell<Option<u32>>,
    on_loss: Option<Box<dyn Fn(String)>>,
    devices: RefCell<HashMap<u32, (Device, DeviceListener)>>,
    metadata: RefCell<HashMap<u32, (Metadata, MetadataListener)>>,
    default_sink: RefCell<Option<String>>,
    configured_sink: RefCell<Option<String>>,
    synced: Cell<Option<i32>>,
}

/// Lists PipeWire `Audio/Sink` nodes, sorted by name. Connects to the PipeWire daemon of the
/// current session and only reads the registry, the "default" metadata and the cards' routes;
/// it never changes the graph. Blocks for one or two server round trips (normally a few
/// milliseconds, at most 3 s).
pub fn output_devices() -> Result<Vec<OutputDevice>> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let registry = core.get_registry_rc()?;
    let found = Rc::new(Found::default());

    let weak = registry.downgrade();
    let state = found.clone();
    let _registry_listener = registry
        .add_listener_local()
        .global(move |global| on_global(global, &state, &weak))
        .register();
    let state = found.clone();
    let _core_listener = core
        .add_listener_local()
        .done(move |id, seq| {
            if id == pw::core::PW_ID_CORE {
                state.synced.set(Some(seq.seq()));
            }
        })
        .register();

    // The first round trip delivers every global (and binds the sinks, cards and metadata);
    // the second delivers the sinks' full properties, the cards' routes and the metadata.
    let deadline = Instant::now() + TIMEOUT;
    for _ in 0..2 {
        let pending = core.sync(0)?.seq();
        while found.synced.get() != Some(pending) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Output("PipeWire did not answer".into()));
            }
            if mainloop.loop_().iterate(Timeout::Finite(left)) < 0 {
                return Err(Error::Output("PipeWire loop failed".into()));
            }
        }
    }

    let default = found
        .default_sink
        .borrow()
        .clone()
        .or_else(|| found.configured_sink.borrow().clone());
    let cards = found.cards.borrow();
    let unplugged = found.ports.borrow().unplugged();
    let sinks: Vec<SinkProps> = found
        .sinks
        .borrow()
        .iter()
        .map(|(_, s)| s.clone())
        .collect();
    let devices = describe(&sinks, &cards, &unplugged, default.as_deref());
    drop(cards);
    // Drop proxies before the core they were created on.
    found.nodes.borrow_mut().clear();
    found.devices.borrow_mut().clear();
    found.metadata.borrow_mut().clear();
    Ok(devices)
}

impl Found {
    pub(super) fn watching(on_loss: impl Fn(String) + 'static) -> Self {
        Self {
            on_loss: Some(Box::new(on_loss)),
            ..Self::default()
        }
    }

    pub(super) fn playing(&self, id: u32) {
        self.playing.set(Some(id));
    }

    fn lost(&self, sink: &SinkProps, port: Option<&str>) {
        if let Some(report) = &self.on_loss {
            let cards = self.cards.borrow();
            let card = sink.device_id.and_then(|id| cards.get(&id));
            report(
                port.map(str::to_owned)
                    .unwrap_or_else(|| friendly_name(&with_card(sink, card), card)),
            );
        }
    }

    fn update_port(&self, card: u32, kind: ParamType, port: Port) {
        let mut ports = self.ports.borrow_mut();
        let playing = self.playing.get();
        let sinks = self.sinks.borrow();
        let sink = sinks
            .iter()
            .find(|(id, s)| Some(*id) == playing && s.device_id == Some(card));
        let device = sink.and_then(|(_, s)| s.profile_device);
        if let Some(lost) = ports.update(card, kind, port, device)
            && let Some((_, sink)) = sink
        {
            self.lost(sink, lost.label.as_deref().filter(|_| lost.headphones));
        }
    }

    pub(super) fn selected(&self, target: Option<&str>) -> Option<u32> {
        let default = self.default_sink.borrow();
        let name = target.or(default.as_deref())?;
        self.sinks.borrow().iter().find_map(|(id, sink)| {
            (sink.node_name == name || sink.serial.as_deref() == target && target.is_some())
                .then_some(*id)
        })
    }

    pub(super) fn is_sink(&self, id: u32) -> bool {
        self.sinks.borrow().iter().any(|(i, _)| *i == id)
    }

    pub(super) fn remove(&self, id: u32) {
        if self.playing.get() == Some(id)
            && let Some((_, sink)) = self.sinks.borrow().iter().find(|(i, _)| *i == id)
        {
            self.lost(sink, None);
        }
        self.sinks.borrow_mut().retain(|(i, _)| *i != id);
        self.nodes.borrow_mut().remove(&id);
        self.cards.borrow_mut().remove(&id);
        if self.devices.borrow_mut().remove(&id).is_some() {
            let mut ports = self.ports.borrow_mut();
            ports.all.retain(|(card, _), _| *card != id);
            ports.active.retain(|(card, _), _| *card != id);
        }
        if self.metadata.borrow_mut().remove(&id).is_some() {
            self.default_sink.take();
            self.configured_sink.take();
        }
    }
}

pub(super) fn on_global(
    global: &GlobalObject<&pw::spa::utils::dict::DictRef>,
    found: &Rc<Found>,
    registry: &pw::registry::RegistryWeak,
) {
    let Some(props) = global.props else { return };
    let get = |key: &str| {
        props
            .get(key)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    match global.type_ {
        ObjectType::Node if props.get("media.class") == Some("Audio/Sink") => {
            let Some(node_name) = get("node.name") else {
                return;
            };
            let mut sink = SinkProps {
                serial: get("object.serial"),
                description: node_name.clone(),
                node_name,
                ..SinkProps::default()
            };
            fill_sink(&mut sink, props);
            found.sinks.borrow_mut().push((global.id, sink));
            let Some(registry) = registry.upgrade() else {
                return;
            };
            let Ok(node) = registry.bind::<Node, _>(global) else {
                return;
            };
            let id = global.id;
            let state = Rc::downgrade(found);
            let listener = node
                .add_listener_local()
                .info(move |info| {
                    let (Some(state), Some(props)) = (state.upgrade(), info.props()) else {
                        return;
                    };
                    if let Some((_, sink)) =
                        state.sinks.borrow_mut().iter_mut().find(|(i, _)| *i == id)
                    {
                        fill_sink(sink, props);
                    }
                })
                .register();
            found.nodes.borrow_mut().insert(global.id, (node, listener));
        }
        ObjectType::Device if props.get("media.class") == Some("Audio/Device") => {
            found.cards.borrow_mut().insert(
                global.id,
                CardProps {
                    description: get("device.description"),
                    bus: get("device.bus"),
                    api: get("device.api"),
                    form_factor: get("device.form-factor"),
                },
            );
            let Some(registry) = registry.upgrade() else {
                return;
            };
            let Ok(device) = registry.bind::<Device, _>(global) else {
                return;
            };
            let card = global.id;
            let state = Rc::downgrade(found);
            let listener = device
                .add_listener_local()
                .param(move |_, kind, _, _, param| {
                    if let Some(state) = state.upgrade()
                        && let Some(port) = param.and_then(pod_value).and_then(|v| Port::parse(&v))
                    {
                        state.update_port(card, kind, port);
                    }
                })
                .register();
            if found.on_loss.is_some() {
                device.subscribe_params(&[ParamType::EnumRoute, ParamType::Route]);
            } else {
                device.enum_params(0, Some(ParamType::EnumRoute), 0, u32::MAX);
            }
            found
                .devices
                .borrow_mut()
                .insert(global.id, (device, listener));
        }
        ObjectType::Metadata if props.get("metadata.name") == Some("default") => {
            let Some(registry) = registry.upgrade() else {
                return;
            };
            let Ok(metadata) = registry.bind::<Metadata, _>(global) else {
                return;
            };
            let state = Rc::downgrade(found);
            let listener = metadata
                .add_listener_local()
                .property(move |subject, key, _type, value| {
                    if let Some(state) = state.upgrade()
                        && subject == pw::core::PW_ID_CORE
                    {
                        let slot = match key {
                            None => {
                                state.default_sink.take();
                                state.configured_sink.take();
                                return 0;
                            }
                            Some("default.audio.sink") => &state.default_sink,
                            Some("default.configured.audio.sink") => &state.configured_sink,
                            _ => return 0,
                        };
                        *slot.borrow_mut() = value.and_then(metadata_name);
                    }
                    0
                })
                .register();
            found
                .metadata
                .borrow_mut()
                .insert(global.id, (metadata, listener));
        }
        _ => {}
    }
}

/// Overwrites `sink`'s fields with those `props` has (registry props first, full node info
/// later).
fn fill_sink(sink: &mut SinkProps, props: &pw::spa::utils::dict::DictRef) {
    let get = |key: &str| {
        props
            .get(key)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    if let Some(description) = get("node.description").or_else(|| get("node.nick")) {
        sink.description = description;
    }
    let set = |slot: &mut Option<String>, key: &str| {
        if let Some(v) = get(key) {
            *slot = Some(v);
        }
    };
    set(&mut sink.nick, "node.nick");
    set(&mut sink.profile_description, "device.profile.description");
    set(&mut sink.bus, "device.bus");
    set(&mut sink.api, "device.api");
    set(&mut sink.form_factor, "device.form-factor");
    if let Some(id) = get("device.id").and_then(|v| v.parse().ok()) {
        sink.device_id = Some(id);
    }
    if let Some(d) = get("card.profile.device").and_then(|v| v.parse().ok()) {
        sink.profile_device = Some(d);
    }
    if let Some(ch) = get("audio.channels").and_then(|v| v.parse::<u8>().ok())
        && ch > 0
    {
        sink.channels = Some(ch);
    }
    set(&mut sink.position, "audio.position");
}

fn pod_value(pod: &Pod) -> Option<Value> {
    PodDeserializer::deserialize_any_from(pod.as_bytes())
        .ok()
        .map(|(_, value)| value)
}

// spa/param/route.h and spa/param/param.h.
const ROUTE_INDEX: u32 = 1;
const ROUTE_NAME: u32 = 4;
const ROUTE_DESCRIPTION: u32 = 5;
const ROUTE_DIRECTION: u32 = 2;
const ROUTE_DEVICE: u32 = 3;
const ROUTE_AVAILABLE: u32 = 7;
const ROUTE_DEVICES: u32 = 11;
const DIRECTION_OUTPUT: u32 = 1;
const AVAILABILITY_NO: u32 = 1;

/// EnumRoute describes a port and the profile devices it serves. Route
/// identifies which port is active for a specific profile device.
#[derive(Clone, Debug, Default)]
struct Port {
    index: i32,
    devices: Vec<i32>,
    unplugged: bool,
    headphones: bool,
    label: Option<String>,
}

impl Port {
    fn parse(route: &Value) -> Option<Self> {
        let Value::Object(route) = route else {
            return None;
        };
        let prop = |key| {
            route
                .properties
                .iter()
                .find(|p| p.key == key)
                .map(|p| &p.value)
        };
        if !matches!(prop(ROUTE_DIRECTION), Some(Value::Id(Id(DIRECTION_OUTPUT)))) {
            return None;
        }
        let Value::Int(index) = prop(ROUTE_INDEX)? else {
            return None;
        };
        let devices = match (prop(ROUTE_DEVICE), prop(ROUTE_DEVICES)) {
            (Some(Value::Int(device)), _) => vec![*device],
            (_, Some(Value::ValueArray(ValueArray::Int(devices)))) => devices.clone(),
            _ => return None,
        };
        let text = |key| match prop(key) {
            Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
            _ => None,
        };
        let name = text(ROUTE_NAME);
        let label = text(ROUTE_DESCRIPTION);
        Some(Self {
            index: *index,
            devices,
            unplugged: matches!(prop(ROUTE_AVAILABLE), Some(Value::Id(Id(AVAILABILITY_NO)))),
            headphones: [name, label].into_iter().flatten().any(is_headphone_port),
            label: label.map(str::to_owned),
        })
    }
}

#[derive(Default)]
struct Ports {
    // (card, route index) and (card, profile device), respectively.
    all: HashMap<(u32, i32), Port>,
    active: HashMap<(u32, i32), Port>,
}

impl Ports {
    /// A speaker and jack may share one profile device. An empty jack
    /// doesn't make that whole device unavailable.
    fn unplugged(&self) -> HashSet<(u32, i32)> {
        let mut missing = HashSet::new();
        for (&(card, _), port) in &self.all {
            if port.unplugged {
                missing.extend(port.devices.iter().map(|&d| (card, d)));
            }
        }
        for (&(card, _), port) in &self.all {
            if !port.unplugged {
                for &device in &port.devices {
                    missing.remove(&(card, device));
                }
            }
        }
        missing
    }

    /// Return a loss only on a transition affecting the playing output.
    /// The initial subscription and changes to inactive jacks are harmless.
    fn update(
        &mut self,
        card: u32,
        kind: ParamType,
        port: Port,
        playing: Option<i32>,
    ) -> Option<Port> {
        if kind == ParamType::EnumRoute {
            let key = (card, port.index);
            let old = self.all.insert(key, port);
            let port = &self.all[&key];
            let device = playing?;
            if port.unplugged && port.devices.contains(&device) && old.is_some_and(|p| !p.unplugged)
            {
                let active = self.active.get(&(card, device));
                if active.is_some_and(|p| p.index == port.index)
                    || self.unplugged().contains(&(card, device))
                {
                    return Some(port.clone());
                }
            }
        } else if kind == ParamType::Route {
            let device = *port.devices.first()?;
            let key = (card, device);
            let old = self.active.insert(key, port)?;
            let current = &self.active[&key];
            if playing == Some(device)
                && ((old.headphones && !current.headphones)
                    || (!old.unplugged && current.unplugged))
            {
                return Some(old);
            }
        }
        None
    }
}

fn is_headphone_port(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("headphone") || name.contains("headset")
}

/// Names, kinds and availability for every sink, sorted by name.
fn describe(
    sinks: &[SinkProps],
    cards: &HashMap<u32, CardProps>,
    unplugged: &HashSet<(u32, i32)>,
    default: Option<&str>,
) -> Vec<OutputDevice> {
    let mut devices: Vec<OutputDevice> = sinks
        .iter()
        .map(|sink| {
            let card = sink.device_id.and_then(|id| cards.get(&id));
            let sink = with_card(sink, card);
            OutputDevice {
                node_name: sink.node_name.clone(),
                description: friendly_name(&sink, card),
                is_default: default == Some(sink.node_name.as_str()),
                kind: kind(&sink),
                available: match (sink.device_id, sink.profile_device) {
                    (Some(card), Some(device)) => !unplugged.contains(&(card, device)),
                    _ => true,
                },
                channels: sink.channels.unwrap_or(2),
                surround_rear_51: sink_uses_rear_51(sink.position.as_deref()),
            }
        })
        .collect();
    // Two sinks that shorten to one name keep their full descriptions.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for d in &devices {
        *seen.entry(d.description.clone()).or_default() += 1;
    }
    for (d, sink) in devices.iter_mut().zip(sinks) {
        if seen[&d.description] > 1 {
            d.description = sink.description.clone();
        }
    }
    devices.sort_by(|a, b| {
        (a.description.to_lowercase(), &a.node_name)
            .cmp(&(b.description.to_lowercase(), &b.node_name))
    });
    devices
}

/// Whether a 5.1 sink's `audio.position` advertises `RL`/`RR` rather than `SL`/`SR`.
/// Standard ALSA `surround51` uses `FL, FR, FC, LFE, RL, RR`, so `true` is the safe default.
fn sink_uses_rear_51(position: Option<&str>) -> bool {
    let Some(pos) = position else {
        return true;
    };
    let has_side = pos.contains("SL") || pos.contains("SR");
    let has_rear = pos.contains("RL") || pos.contains("RR");
    has_rear || !has_side
}

/// The sink's properties, with the card's filling in what the node leaves out.
fn with_card(sink: &SinkProps, card: Option<&CardProps>) -> SinkProps {
    let mut sink = sink.clone();
    if let Some(card) = card {
        sink.bus = sink.bus.or_else(|| card.bus.clone());
        sink.api = sink.api.or_else(|| card.api.clone());
        sink.form_factor = sink.form_factor.or_else(|| card.form_factor.clone());
    }
    sink
}

fn lower(v: &Option<String>) -> String {
    v.as_deref().unwrap_or_default().to_ascii_lowercase()
}

fn kind(sink: &SinkProps) -> DeviceKind {
    let port = format!(
        "{} {} {}",
        lower(&sink.profile_description),
        lower(&sink.nick),
        sink.node_name.to_ascii_lowercase()
    );
    let form = lower(&sink.form_factor);
    if lower(&sink.api) == "bluez5"
        || lower(&sink.bus) == "bluetooth"
        || sink.node_name.starts_with("bluez_")
    {
        DeviceKind::Bluetooth
    } else if port.contains("hdmi") || port.contains("displayport") {
        DeviceKind::Display
    } else if matches!(form.as_str(), "headphone" | "headset") || is_headphone_port(&port) {
        DeviceKind::Headphones
    } else if lower(&sink.bus) == "usb" {
        DeviceKind::Usb
    } else {
        DeviceKind::Speaker
    }
}

/// A built-in card names its ports ("Speaker", "HDMI / DisplayPort 3"); anything else is
/// named after the product, without the profile ("CrinEar Protocol Micro", not
/// "… Analog Stereo").
fn friendly_name(sink: &SinkProps, card: Option<&CardProps>) -> String {
    let profile = sink
        .profile_description
        .as_deref()
        .map(|p| p.strip_suffix(" Output").unwrap_or(p).trim())
        .filter(|p| !p.is_empty());
    if lower(&sink.bus) == "pci"
        && let Some(port) = profile
    {
        return match port.to_ascii_lowercase().as_str() {
            "speaker" | "speakers" => "Built-in Speaker".into(),
            p if p.starts_with("analog") => "Built-in Output".into(),
            _ => port.to_owned(),
        };
    }
    if let Some(name) = card.and_then(|c| c.description.as_deref())
        && !name.trim().is_empty()
        && lower(&sink.bus) != "pci"
    {
        return name.trim().to_owned();
    }
    sink.profile_description
        .as_deref()
        .and_then(|p| sink.description.strip_suffix(p))
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(&sink.description)
        .to_owned()
}

/// Extracts `name` from the metadata's JSON value, e.g. `{ "name": "alsa_output.x" }`.
pub(crate) fn metadata_name(json: &str) -> Option<String> {
    let rest = &json[json.find("\"name\"")? + 6..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start();
    let mut chars = rest.strip_prefix('"')?.chars();
    let mut name = String::new();
    loop {
        match chars.next()? {
            '"' => break,
            '\\' => match chars.next()? {
                'n' => name.push('\n'),
                't' => name.push('\t'),
                c => name.push(c),
            },
            c => name.push(c),
        }
    }
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pw::spa::pod::{Object, Property, PropertyFlags};

    #[test]
    fn parses_default_metadata() {
        assert_eq!(
            metadata_name(r#"{ "name": "alsa_output.pci-0000_00_1f.3.analog-stereo" }"#).as_deref(),
            Some("alsa_output.pci-0000_00_1f.3.analog-stereo")
        );
        assert_eq!(metadata_name(r#"{"name":"a\"b"}"#).as_deref(), Some("a\"b"));
        assert_eq!(metadata_name(r#"{ "name": "" }"#), None);
        assert_eq!(metadata_name("{}"), None);
        assert_eq!(metadata_name(r#"{ "name": 3 }"#), None);
    }

    fn route(direction: u32, available: u32, devices: Vec<i32>) -> Value {
        let prop = |key, value| Property {
            key,
            flags: PropertyFlags::empty(),
            value,
        };
        Value::Object(Object {
            type_: 0,
            id: 0,
            properties: vec![
                prop(1, Value::Int(0)),
                prop(ROUTE_DIRECTION, Value::Id(Id(direction))),
                prop(ROUTE_AVAILABLE, Value::Id(Id(available))),
                prop(ROUTE_DEVICES, Value::ValueArray(ValueArray::Int(devices))),
            ],
        })
    }

    fn unplugged_outputs(route: &Value) -> Vec<i32> {
        Port::parse(route)
            .filter(|p| p.unplugged)
            .map(|p| p.devices)
            .unwrap_or_default()
    }

    #[test]
    fn only_unplugged_output_routes_count() {
        assert_eq!(unplugged_outputs(&route(1, 1, vec![0, 2])), [0, 2]);
        // Plugged in, or unknown (built-in speakers report unknown).
        assert!(unplugged_outputs(&route(1, 2, vec![3])).is_empty());
        assert!(unplugged_outputs(&route(1, 0, vec![3])).is_empty());
        // An unplugged microphone is not an output.
        assert!(unplugged_outputs(&route(0, 1, vec![4])).is_empty());
        assert!(unplugged_outputs(&Value::Int(3)).is_empty());
    }

    fn active(index: i32, device: i32, name: &str, description: &str) -> Port {
        let mut value = route(DIRECTION_OUTPUT, 0, vec![]);
        let Value::Object(obj) = &mut value else {
            unreachable!()
        };
        obj.properties[0].value = Value::Int(index);
        obj.properties.pop();
        for (key, value) in [
            (ROUTE_DEVICE, Value::Int(device)),
            (ROUTE_NAME, Value::String(name.into())),
            (ROUTE_DESCRIPTION, Value::String(description.into())),
        ] {
            obj.properties.push(Property {
                key,
                flags: PropertyFlags::empty(),
                value,
            });
        }
        Port::parse(&value).unwrap()
    }

    #[test]
    fn headphone_to_speaker_on_the_playing_device_is_a_loss() {
        let mut ports = Ports::default();
        let jack = active(1, 6, "analog-output-headphones", "Headphones");
        let speaker = active(2, 6, "analog-output-speaker", "Speaker");
        let mut set = |port| ports.update(58, ParamType::Route, port, Some(6));
        assert!(set(speaker.clone()).is_none());
        assert!(set(jack.clone()).is_none());
        assert!(set(jack).is_none());
        assert!(set(active(3, 7, "headset", "Jack")).is_none());
        assert!(set(active(4, 7, "other", "Speaker")).is_none());
        let lost = set(speaker).unwrap();
        assert_eq!(lost.label.as_deref(), Some("Headphones"));
        assert!(active(5, 6, "analog-output-headset", "Jack").headphones);
        assert!(active(6, 6, "port", "Headphones").headphones);
    }

    #[test]
    fn only_newly_unavailable_playing_ports_pause() {
        let mut ports = Ports::default();
        let mut jack = active(1, 6, "analog-output-headphones", "Headphones");
        let speaker = active(2, 6, "analog-output-speaker", "Speaker");
        let mut set = |port| ports.update(58, ParamType::EnumRoute, port, Some(6));
        jack.unplugged = true;
        assert!(set(jack.clone()).is_none());
        jack.unplugged = false;
        assert!(set(jack.clone()).is_none());
        jack.unplugged = true;
        assert!(set(jack.clone()).is_some());
        assert!(set(jack.clone()).is_none());
        assert!(set(speaker.clone()).is_none());
        jack.unplugged = false;
        assert!(set(jack.clone()).is_none());
        assert!(
            ports
                .update(58, ParamType::Route, speaker, Some(6))
                .is_none()
        );
        jack.unplugged = true;
        assert!(
            ports
                .update(58, ParamType::EnumRoute, jack.clone(), Some(6))
                .is_none()
        );
        assert!(!ports.unplugged().contains(&(58, 6)));
        jack.unplugged = false;
        ports.update(58, ParamType::Route, jack.clone(), Some(6));
        ports.update(58, ParamType::EnumRoute, jack.clone(), Some(6));
        jack.unplugged = true;
        assert!(
            ports
                .update(58, ParamType::EnumRoute, jack, Some(6))
                .is_some()
        );
    }

    #[test]
    fn only_removing_the_playing_sink_reports_a_disconnect() {
        let reason = Rc::new(RefCell::new(None));
        let lost = reason.clone();
        let found = Found::watching(move |name| *lost.borrow_mut() = Some(name));
        let a = laptop("Headphones", "Headphones", 6);
        let b = laptop("Speaker", "Speaker", 3);
        let name = a.node_name.clone();
        found.sinks.borrow_mut().extend([(42, a), (43, b)]);
        assert_eq!(found.selected(None), None);
        found.default_sink.replace(Some(name.clone()));
        assert_eq!(found.selected(None), Some(42));
        found.playing(42);
        found.default_sink.take();
        assert_eq!(found.selected(None), None);
        assert_eq!(found.selected(Some(&name)), Some(42));
        found.remove(43);
        assert!(reason.borrow().is_none());
        found.remove(42);
        assert_eq!(reason.borrow().as_deref(), Some("Headphones"));
    }

    fn laptop(port: &str, nick: &str, profile_device: i32) -> SinkProps {
        SinkProps {
            node_name: format!("alsa_output.pci-0000_00_1f.3.HiFi__{nick}__sink"),
            description: format!("Meteor Lake-P HD Audio Controller {port}"),
            nick: Some(nick.into()),
            profile_description: Some(port.into()),
            device_id: Some(58),
            profile_device: Some(profile_device),
            bus: Some("pci".into()),
            api: Some("alsa".into()),
            form_factor: None,
            serial: None,
            channels: Some(2),
            position: None,
        }
    }

    #[test]
    fn names_kinds_and_availability() {
        let usb = SinkProps {
            node_name: "alsa_output.usb-CrinEar_Protocol_Micro-00.analog-stereo".into(),
            description: "CrinEar Protocol Micro Analog Stereo".into(),
            profile_description: Some("Analog Stereo".into()),
            device_id: Some(70),
            profile_device: Some(0),
            bus: Some("usb".into()),
            ..SinkProps::default()
        };
        let buds = SinkProps {
            node_name: "bluez_output.AA_BB.1".into(),
            description: "Pixel Buds".into(),
            api: Some("bluez5".into()),
            form_factor: Some("headset".into()),
            ..SinkProps::default()
        };
        let sinks = [
            laptop("HDMI / DisplayPort 1 Output", "HDMI 1", 2),
            laptop("Speaker", "Speaker", 3),
            laptop("Headphones", "Headphones", 6),
            usb.clone(),
            buds,
        ];
        let cards = HashMap::from([(
            70,
            CardProps {
                description: Some("CrinEar Protocol Micro".into()),
                ..CardProps::default()
            },
        )]);
        let unplugged = HashSet::from([(58, 2), (58, 6)]);
        let devices = describe(&sinks, &cards, &unplugged, Some(&*sinks[1].node_name));
        let summary: Vec<_> = devices
            .iter()
            .map(|d| (d.description.as_str(), d.kind, d.available, d.is_default))
            .collect();
        assert_eq!(
            summary,
            [
                ("Built-in Speaker", DeviceKind::Speaker, true, true),
                ("CrinEar Protocol Micro", DeviceKind::Usb, true, false),
                ("HDMI / DisplayPort 1", DeviceKind::Display, false, false),
                ("Headphones", DeviceKind::Headphones, false, false),
                ("Pixel Buds", DeviceKind::Bluetooth, true, false),
            ]
        );

        // Without the card's description, the profile is cut from the node's.
        let devices = describe(&[usb], &HashMap::new(), &HashSet::new(), None);
        assert_eq!(devices[0].description, "CrinEar Protocol Micro");
    }

    #[test]
    fn colliding_short_names_keep_their_full_descriptions() {
        let a = SinkProps {
            node_name: "a".into(),
            description: "Card A Speaker".into(),
            profile_description: Some("Speaker".into()),
            bus: Some("pci".into()),
            ..SinkProps::default()
        };
        let b = SinkProps {
            node_name: "b".into(),
            description: "Card B Speaker".into(),
            ..a.clone()
        };
        let names: Vec<_> = describe(&[a, b], &HashMap::new(), &HashSet::new(), None)
            .into_iter()
            .map(|d| d.description)
            .collect();
        assert_eq!(names, ["Card A Speaker", "Card B Speaker"]);
    }
}
