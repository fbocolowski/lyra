// Silent previews. Each keeps its screenshot until the controls are ready.
const $ = id => document.getElementById(id);
const motion = matchMedia("(prefers-reduced-motion: reduce)");

function lyricsPreview() {
  const panel = document.querySelector(".preview");
  const list = panel.querySelector(".verses");
  const lines = [...list.children];
  const play = $("lyrics-play");
  const seek = $("lyrics-seek");
  const words = lines.map((line, i) => {
    const text = line.textContent;
    line.replaceChildren();
    line.tabIndex = -1;
    line.onclick = () => jump(i * 4000);
    return text.split(" ").map((word, j) => {
      const span = document.createElement("span");
      span.textContent = word;
      if (j) line.append(" ");
      line.append(span);
      return span;
    });
  });

  const duration = Number(seek.max) * 1000;
  let position = seek.valueAsNumber * 1000;
  let active = -1, previousTick = -1;
  let centers = [];
  let reduced = motion.matches;
  let visible = false, enabled = !reduced;
  let frame, start;

  // Match Lyra's 640 ms glide across each cue, starting 230 ms early.
  // Wrapped line centers are measured only when the layout changes.
  function follow() {
    const to = Math.min(lines.length - 1, Math.floor((position + 230) / 4000));
    const from = Math.max(0, to - 1);
    const t = Math.min(1, (position + 230 - to * 4000) / 640);
    const y = reduced ? centers[active]
      : centers[from] + (centers[to] - centers[from]) * t * t * (3 - 2 * t);
    list.style.transform = `translateY(${-y}px)`;
  }

  function paint() {
    const i = Math.min(lines.length - 1, Math.floor(position / 4000));
    if (i !== active) {
      if (active >= 0) {
        lines[active].removeAttribute("aria-current");
        lines[active].tabIndex = -1;
      }
      active = i;
      lines[i].setAttribute("aria-current", "true");
      lines[i].tabIndex = 0;
    }
    follow();

    // Halo in lyra-core/src/mock.rs splits 3400 ms evenly between words.
    const count = words[i].length;
    const elapsed = position - i * 4000;
    words[i].forEach((word, k) => {
      const begin = Math.floor(k * 3400 / count);
      const wordMs = Math.floor((k + 1) * 3400 / count) - begin;
      const p = Math.max(0, Math.min(1, (elapsed - begin) / wordMs));
      const amount = reduced ? 0 : Math.sin(Math.PI * p) ** 2 * Math.min(1, wordMs / 900);
      word.style.backgroundPosition = `${(1 - p) * 100}% 0`;
      word.style.transform = `translateY(${-0.085 * amount}em) scale(${1 + 0.04 * amount})`;
    });

    const tick = Math.floor(position / 100);
    if (tick !== previousTick) seek.value = tick / 10;
    if (Math.floor(tick / 10) !== Math.floor(previousTick / 10)) {
      const time = "0:" + String(Math.floor(tick / 10)).padStart(2, "0");
      $("elapsed").textContent = time;
      seek.setAttribute("aria-valuetext", `${time} of 0:44`);
    }
    previousTick = tick;
  }

  function step(now) {
    position = Math.min(duration, Math.max(position, now - start));
    paint();
    if (position < duration) frame = requestAnimationFrame(step);
    else {
      enabled = false;
      sync();
    }
  }

  function sync() {
    cancelAnimationFrame(frame);
    const running = visible && enabled && !document.hidden;
    play.classList.toggle("playing", running);
    play.setAttribute("aria-label", running ? "Pause lyrics preview" : "Play lyrics preview");
    if (running) {
      start = performance.now() - position;
      frame = requestAnimationFrame(step);
    }
  }

  function jump(ms) {
    position = ms;
    start = performance.now() - ms;
    paint();
  }

  play.onclick = () => {
    if (position >= duration) jump(0);
    enabled = !enabled;
    sync();
  };
  seek.oninput = () => jump(seek.valueAsNumber * 1000);
  list.onfocusin = event => {
    if (event.target.matches(":focus-visible")) {
      enabled = false;
      sync();
    }
  };
  list.onkeydown = event => {
    const delta = { ArrowUp: -1, ArrowDown: 1 }[event.key];
    if (!delta) return;
    event.preventDefault();
    const target = lines[active + delta];
    if (target) {
      target.click();
      target.focus({ preventScroll: true });
    }
  };
  document.addEventListener("visibilitychange", sync);
  motion.addEventListener("change", event => {
    reduced = event.matches;
    if (reduced) enabled = false;
    sync();
    paint();
  });
  new ResizeObserver(() => {
    centers = lines.map(line => line.offsetTop + line.offsetHeight / 2);
    paint();
  }).observe(list);
  new IntersectionObserver(([entry]) => {
    visible = entry.isIntersecting;
    sync();
  }, { rootMargin: "0px 0px -76px" }).observe(panel);
  $("lyrics-still").hidden = true;
  panel.hidden = false;
}

// EqualizerPreset::bands in lyra-core, in dB from 32 Hz to 16 kHz.
const presets = {
  Flat: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
  Acoustic: [5, 5, 4, 1, 2, 2, 3, 4, 3, 2],
  "Bass Booster": [5, 4, 3, 2, 1, 0, 0, 0, 0, 0],
  Classical: [5, 4, 3, 2.5, -1.5, -1.5, 0, 2, 3, 4],
  Dance: [4, 7, 5, 0, 2, 3.5, 5, 4.5, 3.5, 0],
  Electronic: [4.5, 4, 1.5, 0, -2, 2, 1, 1.5, 4, 5],
  "Hip-Hop": [5, 4.5, 1.5, 3, -1, -1, 1.5, -0.5, 2, 3],
  Jazz: [4, 3, 1.5, 2, -1.5, -1.5, 0, 1.5, 3, 4],
  Pop: [-1.5, -1, 0, 2, 4, 4, 2, 0, -1.5, -2],
  "R&B": [3, 7, 6, 1.5, -2, -1.5, 2, 3, 3.5, 4],
  Rock: [5, 4, 3, 1.5, -0.5, -1, 0.5, 2.5, 3.5, 4.5],
  "Spoken Word": [-3, -0.5, 0, 1, 3.5, 4.5, 5, 4.5, 2.5, 0],
  "Vocal Booster": [-1.5, -3, -3, 1.5, 3.5, 3.5, 3, 1.5, 0, -1.5],
};

function equalizer() {
  const preset = $("preset");
  const bands = document.querySelector(".bands");
  for (const name of Object.keys(presets)) preset.add(new Option(name));
  const custom = new Option("Custom");
  custom.disabled = true;
  preset.add(custom);

  const sliders = [32, 64, 125, 250, 500, 1000, 2000, 4000, 8000, 16000].map(hz => {
    const label = document.createElement("label");
    const name = hz >= 1000 ? hz / 1000 + "K" : hz;
    label.innerHTML = `<input type="range" min="-12" max="12" step="0.5" aria-label="${hz} Hz">
      <span>${name}</span><b></b>`;
    const input = label.querySelector("input");
    input.oninput = () => {
      preset.value = "Custom";
      draw();
    };
    bands.append(label);
    return input;
  });

  function draw() {
    let path = "", last = 0;
    sliders.forEach((input, i) => {
      const db = input.valueAsNumber;
      const gain = (db > 0 ? "+" : "") + db;
      input.setAttribute("aria-valuetext", gain + " dB");
      input.parentNode.lastElementChild.textContent = gain;
      const y = 120 - db * 10;
      path += i ? `c50 0 50 ${y - last} 100 ${y - last}` : `M50 ${y}`;
      last = y;
    });
    $("curve").setAttribute("d", path);
  }

  function apply(name) {
    preset.value = name;
    sliders.forEach((slider, i) => slider.value = presets[name][i]);
    draw();
  }
  preset.onchange = () => apply(preset.value);
  $("reset").onclick = () => apply("Flat");
  apply("Electronic");
  $("sound-still").hidden = true;
  document.querySelector(".eq").hidden = false;
}

lyricsPreview();
equalizer();
