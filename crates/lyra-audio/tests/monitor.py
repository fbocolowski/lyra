"""Check the complete PCM sequence on an isolated PipeWire null sink, without hardware.

Usage: monitor.py LYRA_AUDIO [CONTROLS_EXAMPLE]
"""
import itertools
import json
import math
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager


@contextmanager
def process(*args, **kwargs):
    child = subprocess.Popen(args, **kwargs)
    try:
        time.sleep(0.4)
        if child.poll() is not None:
            raise RuntimeError(f"{args[0]} exited before setup completed")
        yield child
    finally:
        child.terminate()
        try:
            child.wait(timeout=3)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()


def capture(root, rate, *command):
    """Runs `command` while recording the null sink; returns (stdout, frames)."""
    path = root / "monitor.pcm"
    with path.open("wb") as output, process(
        "pw-record", "--target", "lyra.test", "--raw", "--format", "s32",
        "--channels", "2", "--rate", str(rate), "-P",
        "{ stream.capture.sink = true resample.disable = true }", "-", stdout=output
    ):
        result = subprocess.run(command, check=True, timeout=20, capture_output=True, text=True)
        time.sleep(0.3)
    data = path.read_bytes()
    if len(data) % 8:
        raise RuntimeError("partial frame captured")
    return result.stdout, list(struct.iter_unpack("<ii", data))


def fixture_frames(bits):
    amplitude = 1 << (bits - 1)
    return [(((i * 253) % (2 * amplitude) - amplitude) << (32 - bits),
             (amplitude - 1 - (i * 17) % (2 * amplitude)) << (32 - bits))
            for i in range(4129)]


def exactly(captured, expected, what):
    """`expected` appears once, surrounded only by silence."""
    pack = lambda frames: b"".join(struct.pack("<ii", *f) for f in frames)
    before, match, after = pack(captured).partition(pack(expected))
    if not match or len(before) % 8 or any(before) or any(after):
        raise RuntimeError(f"unexpected PCM: {what}")


def check(binary, root, rate, bits):
    fixture = Path(__file__).parent / "fixtures" / f"{rate}-{bits}.m4a"
    _, captured = capture(root, rate, binary, "--target", "lyra.test", fixture)
    exactly(captured, fixture_frames(bits), f"{rate} Hz / {bits} bit")
    print(f"{rate} Hz / {bits} bit: all 4129 stereo frames match")


def write_wav(path, rate, frames):
    data = b"".join(struct.pack("<ii", *f) for f in frames)
    fmt = struct.pack("<HHIIHH", 1, 2, rate, rate * 8, 8, 32)
    path.write_bytes(b"RIFF" + struct.pack("<I", 36 + len(data)) + b"WAVE"
                     + b"fmt " + struct.pack("<I", len(fmt)) + fmt
                     + b"data" + struct.pack("<I", len(data)) + data)


def audible(frames):
    """Frames from the first non-silent one on."""
    start = next(i for i, f in enumerate(frames) if f != (0, 0))
    return frames[start:]


def rms_db(frames):
    return 10 * math.log10(sum(l * l for l, _ in frames) / len(frames) / 2.0**62)


def check_controls(controls, root):
    """Volume, equalizer, pause and device listing through the public Player API."""
    rate = 48000
    listing = subprocess.run([controls, "--list"], check=True, timeout=10,
                             capture_output=True, text=True).stdout
    if not any(line.split("\t")[0] == "lyra.test" for line in listing.splitlines()):
        raise RuntimeError(f"null sink not listed: {listing!r}")
    print("output_devices lists the null sink:", listing.strip().replace("\t", " | "))

    # Initial volume 0.5 is gain 0.125 (cubic) from the very first frame.
    # 16-bit content shifted to full scale scales exactly by 1/8.
    fixture = Path(__file__).parent / "fixtures" / "44100-16.m4a"
    scaled = [(l >> 3, r >> 3) for l, r in fixture_frames(16)]
    _, captured = capture(root, 44100, controls, "--target", "lyra.test",
                          "--volume", "0.5", fixture)
    exactly(captured, scaled, "initial volume 0.5")
    print("initial volume 0.5: every frame is exactly 1/8 (-18 dB)")

    # Zero-free 24-bit content, two seconds.
    signal = [(((i * 7919) % 8388607 + 1) << 8, -(((i * 104729) % 8388607 + 1) << 8))
              for i in range(2 * rate)]
    wav = root / "signal.wav"
    write_wav(wav, rate, signal)

    # Live volume: untouched, then exactly 1/8, then untouched again at 1.0.
    _, captured = capture(root, rate, controls, "--target", "lyra.test",
                          "--at", "0.8", "volume=0.5", "--at", "1.4", "volume=1", wav)
    played = audible(captured)[:len(signal)]
    kinds = "".join("O" if p == f else "S" if p == (f[0] >> 3, f[1] >> 3) else "X"
                    for p, f in zip(played, signal))
    runs = [(k, len(list(g))) for k, g in itertools.groupby(kinds)]
    if len(played) != len(signal) or [k for k, _ in runs] != ["O", "S", "O"]:
        raise RuntimeError(f"live volume: {runs[:8]}")
    print(f"live volume: {runs[0][1]} frames untouched, {runs[1][1]} exactly 1/8, "
          f"{runs[2][1]} untouched after returning to 1.0")

    # Pause: the same frames with only silence inserted; position frozen.
    out, captured = capture(root, rate, controls, "--target", "lyra.test",
                            "--at", "0.5", "pause", "--at", "1.0", "resume", wav)
    exactly([f for f in captured if f != (0, 0)], signal, "pause and resume")
    at = {line.split()[1]: int(line.split()[-1]) for line in out.splitlines()
          if line.startswith("action ")}
    states = [line.split()[1] for line in out.splitlines() if line.startswith("state ")]
    if not (at["resume"] - at["pause"] < 4096 and states[-1] == "Finished"
            and "Paused" in states and f"frames {len(signal)}" in out):
        raise RuntimeError(f"pause: {out}")
    print(f"pause/resume: bit-exact, position {at['pause']} -> {at['resume']}, states {states}")

    # Equalizer: off is exact, +6 dB at 1 kHz is +6 dB, applied live.
    # 24-bit content: PipeWire's float conversion keeps 24 bits, not 32.
    tone = [(round(math.sin(2 * math.pi * 1000 * i / rate + 0.3) * 0.1 * 2**23) << 8,) * 2
            for i in range(3 * rate // 2)]
    write_wav(wav, rate, tone)
    _, captured = capture(root, rate, controls, "--target", "lyra.test",
                          "--at", "0.75", "eq=0,0,0,0,0,0,6,0,0,0,0", wav)
    played = audible(captured)[:len(tone)]
    if played[:rate // 4] != tone[:rate // 4]:
        raise RuntimeError("equalizer off is not exact")
    gain = rms_db(played[-rate // 4:]) - rms_db(tone[-rate // 4:])
    if abs(gain - 6.0) > 0.2:
        raise RuntimeError(f"equalizer gain {gain:.2f} dB")
    print(f"equalizer: bypass exact, live +6 dB band measured {gain:+.2f} dB")

    # A preset (Dance) on a full-scale bass tone is limited to -1 dBFS instead of clipped.
    # Switched off, playback returns to the source without losing or repeating a frame.
    loud = [(round(math.sin(2 * math.pi * 64 * i / rate + 0.3) * (2**23 - 1)) << 8,) * 2
            for i in range(2 * rate)]
    write_wav(wav, rate, loud)
    out, captured = capture(root, rate, controls, "--target", "lyra.test",
                            "--eq", "0,4,7,5,0,2,3.5,5,4.5,3.5,0", "--at", "0.75", "eq=off", wav)
    played = audible(captured)[:len(loud)]
    peak = 20 * math.log10(max(abs(l) for l, _ in played[:rate // 2]) / 2**31)
    if not -1.1 < peak < -0.999:
        raise RuntimeError(f"preset peak {peak:.2f} dBFS")
    if played[-rate // 4:] != loud[-rate // 4:] or f"frames {len(loud)}" not in out:
        raise RuntimeError(f"not exact after switching the equalizer off: {out}")
    print(f"equalizer: full-scale bass with a preset peaks at {peak:.2f} dBFS, exact once off")


def check_dual_output(binary, root):
    """Extra links must disappear while the original stream finishes normally."""
    path = root / "silence.wav"
    write_wav(path, 48000, [(0, 0)] * 96000)
    for args in [(), ("--target", "lyra.test")]:
        with process(binary, *args, path, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                     text=True) as player:
            for ch in ("FL", "FR"):
                subprocess.run(["pw-link", f"lyra.audio:output_{ch}", f"lyra.speaker:playback_{ch}"],
                               check=True, timeout=3)
            deadline = time.monotonic() + 1
            while True:
                links = subprocess.check_output(["pw-link", "-l"], text=True, timeout=3)
                if "lyra.speaker:playback_" not in links and all(
                    f"lyra.audio:output_{ch}\n  |-> lyra.test:playback_{ch}" in links
                    for ch in ("FL", "FR")
                ):
                    break
                if player.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError(f"expected only the original stereo route: {links}")
                time.sleep(0.02)
            out, error = player.communicate(timeout=4)
            if player.returncode or "96000 frames submitted" not in out:
                raise RuntimeError(f"playback interrupted: {out} {error}")
            print(f"{args or 'default'}: extra links removed, all 96000 frames submitted")


def node(name):
    objects = json.loads(subprocess.check_output(["pw-dump"], timeout=3))
    return next(o for o in objects if o["type"] == "PipeWire:Interface:Node"
                and o["info"]["props"].get("node.name") == name)


def set_default(name):
    subprocess.run(["wpctl", "set-default", str(node(name)["id"])], check=True, timeout=3)


def stereo_route(name):
    deadline = time.monotonic() + 1
    while True:
        links = subprocess.check_output(["pw-link", "-l"], text=True, timeout=3)
        if links.count("|-> ") == 2 and all(
            f"lyra.audio:output_{ch}\n  |-> {name}:playback_{ch}" in links
            for ch in ("FL", "FR")
        ):
            return
        if time.monotonic() >= deadline:
            raise RuntimeError(f"expected a stereo route to {name}: {links}")
        time.sleep(0.02)


def check_move(binary, root):
    path = root / "move.wav"
    write_wav(path, 48000, [(123456, -123456)] * 96000)
    for args in [(), ("--target", "lyra.test")]:
        with process(binary, *args, path, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                     text=True) as player:
            stereo_route("lyra.test")
            props = node("lyra.audio")["info"]["props"]
            if not args and any(k in props for k in
                                ("target.object", "node.dont-move", "node.dont-fallback")):
                raise RuntimeError(f"default stream was pinned: {props}")
            set_default("lyra.speaker")
            time.sleep(0.2)
            stereo_route("lyra.test" if args else "lyra.speaker")
            if node("lyra.audio")["info"]["props"]["object.serial"] != props["object.serial"]:
                raise RuntimeError("stream restarted during the move")
            out, error = player.communicate(timeout=4)
            if player.returncode or "96000 frames submitted" not in out:
                raise RuntimeError(f"playback interrupted: {out} {error}")
            result = "stayed pinned" if args else "followed the new default"
            print(f"{args or 'default'}: {result}, one stereo route, all 96000 frames submitted")
        set_default("lyra.test")


def make_headphones():
    subprocess.run(["pw-cli", "create-node", "adapter", """{
        factory.name = support.null-audio-sink
        node.name = lyra.headphones
        node.description = Headphones
        media.class = Audio/Sink
        object.linger = true
        audio.position = [ FL FR ]
    }"""], check=True, timeout=3, capture_output=True)
    time.sleep(0.1)
    return node("lyra.headphones")["id"]


def check_disconnect(controls, root, explicit, reconnect=False):
    path = root / "disconnect.wav"
    write_wav(path, 48000, [(123456 << 8, -123456 << 8)] * 96000)
    headphones = make_headphones()
    args = ("--target", "lyra.headphones") if explicit else ()
    if not explicit:
        set_default("lyra.headphones")
    monitor = root / "fallback.pcm"
    with monitor.open("wb") as output, process(
        "pw-record", "--target", "lyra.test", "--raw", "--format", "s32",
        "--channels", "2", "--rate", "48000", "-P",
        "{ stream.capture.sink = true }", "-", stdout=output
    ) as recorder, process(
        controls, *args, "--at", "1.6", "resume", path, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, text=True
    ) as player:
        links = subprocess.check_output(["pw-link", "-l"], text=True, timeout=3)
        if not all(f"lyra.audio:output_{ch}\n  |-> lyra.headphones:playback_{ch}" in links
                   for ch in ("FL", "FR")):
            raise RuntimeError(f"headphones not playing: {links}")
        subprocess.run(["pw-cli", "destroy", str(headphones)], check=True, timeout=3)
        time.sleep(0.45)
        if player.poll() is not None:
            raise RuntimeError(f"player exited on disconnect: {player.communicate()}")
        recorder.terminate()
        recorder.wait(timeout=3)
        pcm = monitor.read_bytes()
        if not pcm or any(pcm):
            raise RuntimeError(f"expected only silence on fallback, {len(pcm)} bytes captured")
        if reconnect:
            headphones = make_headphones()
        time.sleep(0.85)
        stereo_route("lyra.headphones" if reconnect else "lyra.test")
        out, error = player.communicate(timeout=5)
        paused = [int(line.split()[-1]) for line in out.splitlines() if line.startswith("state Paused")]
        if (player.returncode or len(paused) != 1 or not 0 < paused[0] < 96000
                or "disconnected Headphones" not in out or "Failed" in out
                or f"action resume at {paused[0]}" not in out or "frames 96000" not in out
                or ("not connected" in error) != (explicit and not reconnect)):
            raise RuntimeError(f"disconnect: {out} {error}")
        dest = "reconnected headphones" if reconnect else "default"
        print(f"{args or 'default'}: paused at {paused[0]} on disconnect, fallback silent, "
              f"resumed on {dest}, all 96000 frames submitted")
    if reconnect:
        subprocess.run(["pw-cli", "destroy", str(headphones)], check=True, timeout=3)
    set_default("lyra.test")


def check_no_default(binary, root):
    path = root / "no-default.wav"
    write_wav(path, 48000, [(123456, -123456)] * 48000)
    subprocess.run(["pw-metadata", "-d", "0", "default.audio.sink"], check=True,
                   timeout=3, capture_output=True)
    with process(binary, path, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                 text=True) as player:
        metadata = subprocess.check_output(["pw-metadata"], text=True, timeout=3)
        if "default.audio.sink" in metadata:
            raise RuntimeError(f"default unexpectedly restored: {metadata}")
        stereo_route("lyra.test")
        out, error = player.communicate(timeout=4)
        if player.returncode or "48000 frames submitted" not in out:
            raise RuntimeError(f"no default: {out} {error}")
        print("missing default metadata: all 48000 frames submitted")


def check_fixed_rate(binary, temp_parent):
    """On a 48 kHz-only graph (like laptop speakers), default playback resamples and
    succeeds while --strict-rate refuses the rate mismatch."""
    fixture = Path(__file__).parent / "fixtures" / "44100-16.m4a"
    with tempfile.TemporaryDirectory(prefix="lyra-fixed48-", dir=temp_parent) as temp:
        root = Path(temp)
        env = dict(os.environ, HOME=temp, XDG_RUNTIME_DIR=temp, PIPEWIRE_RUNTIME_DIR=temp,
                   XDG_CONFIG_HOME=temp, XDG_STATE_HOME=temp, XDG_CACHE_HOME=temp,
                   PIPEWIRE_REMOTE="pipewire-0", GIO_USE_VFS="local")
        config = root / "pipewire/pipewire.conf.d"
        config.mkdir(parents=True)
        (config / "test.conf").write_text("""
context.properties = {
  default.clock.rate = 48000
  default.clock.allowed-rates = [ 48000 ]
}
context.objects = [
  { factory = adapter args = {
    factory.name = support.null-audio-sink
    node.name = lyra.fixed48
    media.class = Audio/Sink
    audio.position = [ FL FR ]
  } }
]
""")
        with process("pipewire", env=env), process("wireplumber", "-p", "policy", env=env):
            ok = subprocess.run([binary, "--target", "lyra.fixed48", fixture],
                                env=env, timeout=20, capture_output=True, text=True)
            if ok.returncode != 0:
                raise RuntimeError(f"default 44.1->48 failed: {ok.stderr}")
            strict = subprocess.run([binary, "--strict-rate", "--target", "lyra.fixed48", fixture],
                                    env=env, timeout=20, capture_output=True, text=True)
            if strict.returncode == 0:
                raise RuntimeError("--strict-rate should have rejected 44.1 kHz on a 48 kHz graph")
            print(f"fixed 48 kHz sink: default resampled ok, --strict-rate rejected ({strict.stderr.strip()})")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="lyra-audio-") as temp:
        root = Path(temp)
        os.environ.update(HOME=temp, XDG_RUNTIME_DIR=temp, PIPEWIRE_RUNTIME_DIR=temp,
                          XDG_CONFIG_HOME=temp, XDG_STATE_HOME=temp, XDG_CACHE_HOME=temp,
                          PIPEWIRE_REMOTE="pipewire-0", GIO_USE_VFS="local")
        config = root / "pipewire/pipewire.conf.d"
        config.mkdir(parents=True)
        (config / "test.conf").write_text("""
context.properties = { default.clock.allowed-rates = [ 44100 48000 96000 192000 ] }
context.objects = [
  { factory = adapter args = {
    factory.name = support.null-audio-sink
    node.name = lyra.speaker
    media.class = Audio/Sink
    audio.position = [ FL FR ]
  } }
  { factory = adapter args = {
    factory.name = support.null-audio-sink
    node.name = lyra.test
    priority.session = 2000
    media.class = Audio/Sink
    audio.position = [ FL FR ]
  } }
]
""")
        # The policy-only profile never discovers physical devices.
        with process("pipewire"), process("wireplumber", "-p", "policy"):
            for hz, depth in [(44100, 16), (192000, 24)]:
                check(sys.argv[1], root, hz, depth)
                time.sleep(0.5)
            check_dual_output(sys.argv[1], root)
            check_move(sys.argv[1], root)
            if len(sys.argv) > 2:
                check_controls(sys.argv[2], root)
                check_disconnect(sys.argv[2], root, explicit=False)
                check_disconnect(sys.argv[2], root, explicit=True)
                check_disconnect(sys.argv[2], root, explicit=True, reconnect=True)
            check_no_default(sys.argv[1], root)
        check_fixed_rate(sys.argv[1], root)
