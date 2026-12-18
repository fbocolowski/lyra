//! Artwork: fetched with `Catalog::image` and decoded on workers, kept as Rune `Pixels` in a
//! small LRU, with each image's dominant colours. Mock mode has no images; views then draw a
//! gradient placeholder from `Artwork::bg_color` (see `ui::art`).

use std::collections::{HashMap, VecDeque};

use lyra_core::Artwork;
use rune::Pixels;

use crate::backend::Backend;
use crate::theme::Palette;

/// Card and row artwork, in pixels (2× a 180 pt card).
pub const SMALL: u32 = 360;
/// Heroes and full-screen Now Playing.
pub const LARGE: u32 = 600;
const CAP: usize = 96;
/// Upper bound on decoded RGBA pixel memory kept in RAM (~48 MiB).
const MAX_BYTES: usize = 48 * 1024 * 1024;

pub struct Art {
    pub px: Pixels,
    pub palette: Palette,
    bytes: usize,
}

/// A decoded image, built on a worker and turned into `Pixels` on the UI thread.
pub struct Decoded {
    side: u32,
    rgba: Vec<u8>,
    palette: Palette,
}

#[derive(Default)]
enum Slot {
    #[default]
    Empty,
    Loading,
    Ready(Art),
    Missing,
}

#[derive(Default)]
struct Entry {
    small: Slot,
    large: Slot,
}

impl Entry {
    fn slot(&self, large: bool) -> &Slot {
        if large { &self.large } else { &self.small }
    }
    fn slot_mut(&mut self, large: bool) -> &mut Slot {
        if large {
            &mut self.large
        } else {
            &mut self.small
        }
    }
    fn best(&self) -> Option<&Art> {
        match (&self.large, &self.small) {
            (Slot::Ready(a), _) | (_, Slot::Ready(a)) => Some(a),
            _ => None,
        }
    }
    fn bytes(&self) -> usize {
        let size = |s: &Slot| match s {
            Slot::Ready(a) => a.bytes,
            _ => 0,
        };
        size(&self.small) + size(&self.large)
    }
}

#[derive(Default)]
pub struct ArtCache {
    /// Keyed by `Artwork::url_template` so lookups need zero string formatting or allocation.
    map: HashMap<String, Entry>,
    /// Finished entries, least recently requested first.
    order: VecDeque<String>,
    /// Total decoded RGBA bytes currently held across all entries.
    bytes: usize,
}

impl ArtCache {
    /// Marks `template` at size `px` as wanted. True when the caller should fetch it; a repeat
    /// request for a ready image only refreshes its place in the LRU.
    pub fn claim(&mut self, template: &str, px: u32) -> bool {
        let large = px >= LARGE;
        if let Some(entry) = self.map.get_mut(template) {
            // Never downgrade: if the large variant is already ready, satisfy small requests too.
            if !large && matches!(entry.large, Slot::Ready(_)) {
                touch_order(&mut self.order, template);
                return false;
            }
            return match entry.slot(large) {
                Slot::Empty => {
                    *entry.slot_mut(large) = Slot::Loading;
                    true
                }
                Slot::Ready(_) => {
                    touch_order(&mut self.order, template);
                    false
                }
                Slot::Loading | Slot::Missing => false,
            };
        }
        let mut entry = Entry::default();
        *entry.slot_mut(large) = Slot::Loading;
        self.map.insert(template.to_string(), entry);
        true
    }

    pub fn finish(&mut self, template: String, px: u32, decoded: Option<Decoded>) {
        let large = px >= LARGE;
        // A slow thumbnail may finish after its large replacement.
        if !large
            && self
                .map
                .get(&template)
                .is_some_and(|e| matches!(e.large, Slot::Ready(_)))
        {
            return;
        }
        let slot = decoded.map_or(Slot::Missing, |d| {
            let bytes = d.rgba.len();
            let px = Pixels::new();
            px.set(d.side, d.side, d.rgba);
            Slot::Ready(Art {
                px,
                palette: d.palette,
                bytes,
            })
        });
        let entry = self.map.entry(template.clone()).or_default();
        let before = entry.bytes();
        // Once the large image is ready, release the smaller buffer (~518 KB) immediately.
        if large && matches!(slot, Slot::Ready(_)) {
            entry.small = Slot::Empty;
        }
        *entry.slot_mut(large) = slot;
        self.bytes = self.bytes.saturating_sub(before) + entry.bytes();
        // A failed fetch used to stay in the map forever and not count toward the cap.
        // Remembering it lets a later visit retry once the failure has been evicted,
        // and a second finish of the same cover cannot evict the image it just stored.
        remember(&mut self.order, &mut self.map, &mut self.bytes, template);
    }

    /// The best decoded image for `art`, large first. Zero allocations.
    pub fn get(&self, art: Option<&Artwork>) -> Option<&Art> {
        let art = art.filter(|a| !a.url_template.is_empty())?;
        self.map.get(&art.url_template)?.best()
    }

    /// The palette to tint with: the image's own colours once decoded, Apple's hints before.
    pub fn palette(&self, art: Option<&Artwork>) -> Palette {
        self.get(art)
            .map(|a| a.palette)
            .unwrap_or_else(|| Palette::from_artwork(art))
    }

    /// Clears cached `Missing` slots so artwork skipped while in Offline Mode can load online.
    pub fn clear_missing(&mut self) {
        self.map.retain(|_, entry| {
            if matches!(entry.small, Slot::Missing) {
                entry.small = Slot::Empty;
            }
            if matches!(entry.large, Slot::Missing) {
                entry.large = Slot::Empty;
            }
            !matches!((&entry.small, &entry.large), (Slot::Empty, Slot::Empty))
        });
        self.order.retain(|key| self.map.contains_key(key));
    }
}

fn touch_order(order: &mut VecDeque<String>, key: &str) {
    if let Some(i) = order.iter().position(|u| u == key)
        && let Some(u) = order.remove(i)
    {
        order.push_back(u);
    }
}

fn remember(
    order: &mut VecDeque<String>,
    map: &mut HashMap<String, Entry>,
    total_bytes: &mut usize,
    key: String,
) {
    order.retain(|existing| existing != &key);
    order.push_back(key);
    while order.len() > CAP || (order.len() > 1 && *total_bytes > MAX_BYTES) {
        let Some(old) = order.pop_front() else {
            break;
        };
        if let Some(removed) = map.remove(&old) {
            *total_bytes = total_bytes.saturating_sub(removed.bytes());
        }
    }
}

/// Worker side: local download store first, then remote HTTP unless `offline_mode` is on.
pub fn fetch(
    be: &Backend,
    template: &str,
    url: &str,
    side: u32,
    check_downloads: bool,
    offline_mode: bool,
) -> Option<Decoded> {
    fetch_with(
        |tpl| {
            #[cfg(feature = "real")]
            if check_downloads && !be.mock {
                return lyra_player::download_store()
                    .ok()
                    .and_then(|store| store.artwork(tpl));
            }
            let _ = (tpl, check_downloads);
            None
        },
        |remote| be.catalog.image(remote).ok(),
        template,
        url,
        side,
        offline_mode,
    )
}

pub(crate) fn fetch_with(
    local_bytes: impl FnOnce(&str) -> Option<Vec<u8>>,
    remote_bytes: impl FnOnce(&str) -> Option<Vec<u8>>,
    template: &str,
    url: &str,
    side: u32,
    offline_only: bool,
) -> Option<Decoded> {
    if let Some(bytes) = local_bytes(template)
        && let Some(decoded) = decode(&bytes, side)
    {
        return Some(decoded);
    }
    if offline_only {
        return None;
    }
    let bytes = remote_bytes(url)?;
    decode(&bytes, side)
}

fn decode(bytes: &[u8], side: u32) -> Option<Decoded> {
    let rgba =
        rune::image::raster_rgba_cover(bytes, side, rune::image::ImageLimits::default()).ok()?;
    let palette = dominant(&rgba);
    Some(Decoded {
        side,
        rgba,
        palette,
    })
}

/// Dominant colours: the mean colour (background) and the strongest hue bucket weighted by
/// chroma and brightness (accent).
pub fn dominant(rgba: &[u8]) -> Palette {
    const INV_255: f32 = 1.0 / 255.0;
    let pixels = rgba.as_chunks::<4>().0;
    // Cap sampled pixels at ~2,048 with an odd stride so large 600×600 covers stay sub-millisecond.
    let step = ((pixels.len() / 2048) | 1).max(7);
    let mut mean = [0u64; 3];
    let mut n = 0u64;
    let mut buckets = [[0f32; 4]; 12];
    for &[r, g, b, a] in pixels.iter().step_by(step) {
        if a < 128 {
            continue;
        }
        mean[0] += r as u64;
        mean[1] += g as u64;
        mean[2] += b as u64;
        n += 1;
        let (rf, gf, bf) = (r as f32 * INV_255, g as f32 * INV_255, b as f32 * INV_255);
        let max = rf.max(gf).max(bf);
        let min = rf.min(gf).min(bf);
        let chroma = max - min;
        if chroma < 0.12 || max < 0.18 {
            continue;
        }
        let hue = if max == rf {
            ((gf - bf) / chroma).rem_euclid(6.0)
        } else if max == gf {
            (bf - rf) / chroma + 2.0
        } else {
            (rf - gf) / chroma + 4.0
        } * 60.0;
        let w = chroma * chroma * max;
        let bin = &mut buckets[((hue / 30.0) as usize).min(11)];
        bin[0] += rf * w;
        bin[1] += gf * w;
        bin[2] += bf * w;
        bin[3] += w;
    }
    if n == 0 {
        return Palette::default();
    }
    let bg = mean.map(|c| (c / n) as u8);
    let best = buckets
        .iter()
        .max_by(|a, b| a[3].total_cmp(&b[3]))
        .copied()
        .unwrap_or_default();
    let accent = if best[3] > 0.0 {
        [0, 1, 2].map(|i| (best[i] / best[3] * 255.0) as u8)
    } else {
        bg
    };
    Palette::from_rgb(bg, accent)
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};

    use super::{ArtCache, CAP, Decoded, Entry, LARGE, SMALL, Slot, remember};
    use crate::theme::Palette;

    #[test]
    fn a_failed_fetch_is_not_retried_until_it_is_evicted() {
        let mut cache = ArtCache::default();
        assert!(cache.claim("https://example.test/miss/{w}x{h}.jpg", SMALL));
        assert!(!cache.claim("https://example.test/miss/{w}x{h}.jpg", SMALL));
        cache.finish("https://example.test/miss/{w}x{h}.jpg".into(), SMALL, None);
        assert!(
            !cache.claim("https://example.test/miss/{w}x{h}.jpg", SMALL),
            "a miss must not refetch on every claim"
        );
        for i in 0..CAP {
            let tpl = format!("https://example.test/{i}/{{w}}x{{h}}.jpg");
            assert!(cache.claim(&tpl, SMALL));
            cache.finish(tpl, SMALL, None);
        }
        assert!(
            cache.claim("https://example.test/miss/{w}x{h}.jpg", SMALL),
            "an evicted miss should be fetched again"
        );
    }

    #[test]
    fn finishing_the_same_url_twice_does_not_drop_it_early() {
        let mut map = HashMap::new();
        let mut order = VecDeque::new();
        let mut bytes = 0;
        let missing = || Entry {
            small: Slot::Missing,
            large: Slot::Empty,
        };
        remember(
            &mut order,
            &mut map,
            &mut bytes,
            "https://example.test/a.jpg".into(),
        );
        map.insert("https://example.test/a.jpg".into(), missing());
        remember(
            &mut order,
            &mut map,
            &mut bytes,
            "https://example.test/a.jpg".into(),
        );
        assert_eq!(
            order
                .iter()
                .filter(|url| url.as_str() == "https://example.test/a.jpg")
                .count(),
            1
        );
        for i in 0..CAP - 1 {
            let url = format!("https://example.test/{i}.jpg");
            map.insert(url.clone(), missing());
            remember(&mut order, &mut map, &mut bytes, url);
        }
        assert!(
            map.contains_key("https://example.test/a.jpg"),
            "the refreshed url should survive until it is actually the oldest"
        );
    }

    fn dummy(side: u32) -> Option<Decoded> {
        Some(Decoded {
            side,
            rgba: vec![255; (side * side * 4) as usize],
            palette: Palette::default(),
        })
    }

    #[test]
    fn byte_budget_evicts_oldest_large_covers_before_entry_cap() {
        let mut cache = ArtCache::default();
        // Each 600×600 cover is 1.44 MiB; 40 covers exceed the 48 MiB budget well below CAP=96.
        for i in 0..40 {
            let tpl = format!("https://example.test/large-{i}/{{w}}x{{h}}.jpg");
            assert!(cache.claim(&tpl, LARGE));
            cache.finish(tpl, LARGE, dummy(LARGE));
        }
        assert!(cache.bytes <= super::MAX_BYTES);
        assert!(
            !cache
                .map
                .contains_key("https://example.test/large-0/{w}x{h}.jpg")
        );
        assert!(
            cache
                .map
                .contains_key("https://example.test/large-39/{w}x{h}.jpg")
        );
    }

    #[test]
    fn late_thumbnail_does_not_repopulate_a_replaced_buffer() {
        let mut cache = ArtCache::default();
        assert!(cache.claim("cover", SMALL));
        assert!(cache.claim("cover", LARGE));
        cache.finish("cover".into(), LARGE, dummy(1));
        cache.finish("cover".into(), SMALL, dummy(1));
        assert!(matches!(cache.map["cover"].small, Slot::Empty));
        assert!(matches!(cache.map["cover"].large, Slot::Ready(_)));
    }

    #[test]
    fn large_upgrade_releases_small_buffer_and_serves_both_sizes() {
        let mut cache = ArtCache::default();
        let tpl = "https://example.test/cover/{w}x{h}.jpg";
        assert!(cache.claim(tpl, SMALL));
        cache.finish(tpl.into(), SMALL, dummy(4));
        assert!(matches!(cache.map[tpl].small, Slot::Ready(_)));

        assert!(cache.claim(tpl, LARGE));
        cache.finish(tpl.into(), LARGE, dummy(8));
        assert!(matches!(cache.map[tpl].large, Slot::Ready(_)));
        assert!(
            matches!(cache.map[tpl].small, Slot::Empty),
            "small buffer should be released once large is ready"
        );
        assert!(
            !cache.claim(tpl, SMALL),
            "ready large image satisfies subsequent small claims"
        );
    }

    fn test_png_1x1(rgb: [u8; 3]) -> Vec<u8> {
        use flate2::{Compression, Crc, write::ZlibEncoder};
        use std::io::Write;

        fn chunk(kind: &[u8; 4], data: &[u8], out: &mut Vec<u8>) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let mut crc = Crc::new();
            crc.update(kind);
            crc.update(data);
            out.extend_from_slice(&crc.sum().to_be_bytes());
        }

        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(b"IHDR", &ihdr, &mut png);

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&[0, rgb[0], rgb[1], rgb[2]]).unwrap();
        let idat = enc.finish().unwrap();
        chunk(b"IDAT", &idat, &mut png);
        chunk(b"IEND", &[], &mut png);
        png
    }

    #[test]
    fn local_download_artwork_takes_precedence_and_offline_mode_skips_http() {
        let local_png = test_png_1x1([220, 40, 60]);
        let remote_png = test_png_1x1([40, 120, 220]);
        let tpl = "https://example.test/cover/{w}x{h}.jpg";
        let url = "https://example.test/cover/360x360.jpg";

        // 1. Local download store artwork hits with zero remote HTTP call (even offline).
        let decoded = super::fetch_with(
            |t| {
                assert_eq!(t, tpl);
                Some(local_png.clone())
            },
            |_| panic!("must not fetch remotely when local download artwork exists"),
            tpl,
            url,
            16,
            true,
        )
        .expect("local PNG decodes");
        assert_eq!(decoded.side, 16);

        // 2. Missing local artwork in Offline Mode skips HTTP cleanly.
        let offline_miss = super::fetch_with(
            |_| None,
            |_| panic!("must not hit HTTP in offline mode"),
            tpl,
            url,
            16,
            true,
        );
        assert!(offline_miss.is_none());

        // 3. Missing local artwork while online falls back to remote HTTP.
        let remote_hit = super::fetch_with(
            |_| None,
            |u| {
                assert_eq!(u, url);
                Some(remote_png.clone())
            },
            tpl,
            url,
            16,
            false,
        )
        .expect("remote fallback decodes");
        assert_eq!(remote_hit.side, 16);

        // 4. Clearing missing slots lets offline misses retry once back online.
        let mut cache = ArtCache::default();
        assert!(cache.claim("miss", SMALL));
        cache.finish("miss".into(), SMALL, None);
        assert!(cache.claim("hit", SMALL));
        cache.finish("hit".into(), SMALL, dummy(4));
        assert!(!cache.claim("miss", SMALL));
        cache.clear_missing();
        assert!(cache.claim("miss", SMALL));
        assert!(!cache.claim("hit", SMALL));
    }
}
