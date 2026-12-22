// Everything here is optional: without JavaScript the page is a plain, readable document.
const root = document.documentElement;
const $ = (id) => document.getElementById(id);
const still = matchMedia("(prefers-reduced-motion: reduce)");

for (const button of document.querySelectorAll("[data-copy]")) {
  const label = button.textContent;
  button.addEventListener("click", async () => {
    const code = $(button.dataset.copy);
    try {
      await navigator.clipboard.writeText(code.textContent);
      button.textContent = "Copied";
    } catch {
      getSelection().selectAllChildren(code);
      button.textContent = "Press Ctrl+C";
    }
    setTimeout(() => (button.textContent = label), 2000);
  });
}

const themes = [...document.querySelectorAll(".theme")];
for (const button of themes) {
  button.addEventListener("click", () => {
    const name = button.dataset.themeName;
    if (name) root.dataset.theme = name;
    else delete root.dataset.theme;
    for (const other of themes) other.setAttribute("aria-pressed", String(other === button));
  });
}

// The bars grow once, when they first come into view.
const rates = document.querySelector(".rates");
if (!still.matches) {
  rates.classList.add("wait");
  new IntersectionObserver((entries, observer) => {
    if (!entries.some((entry) => entry.isIntersecting)) return;
    observer.disconnect();
    rates.classList.add("fill");
    rates.classList.remove("wait");
  }, { threshold: 0.25 }).observe(rates);
}

// The page is the song: scrolling moves the playback bar, and the bar scrolls the page.
const bar = document.querySelector(".playbar");
const tracks = [...document.querySelectorAll("[data-track]")];
const list = document.querySelector(".lines");
const lines = [...list.children];
const seek = $("seek");
const room = () => Math.max(1, root.scrollHeight - innerHeight);
const jump = (top) => scrollTo({ top, behavior: "instant" });
const top = (el) => el.getBoundingClientRect().top + scrollY;

const current = () => {
  if (scrollY >= room() - 2) return tracks.length - 1;
  return Math.max(0, tracks.findLastIndex((el) => el.getBoundingClientRect().top <= innerHeight * 0.45));
};

const sync = () => {
  const progress = Math.min(1, Math.max(0, scrollY / room()));
  root.style.setProperty("--progress", progress);
  if (document.activeElement !== seek || !seek.matches(":active")) seek.value = Math.round(progress * 1000);
  const name = tracks[current()].dataset.track;
  if ($("track").textContent !== name) $("track").textContent = name;
  seek.setAttribute("aria-valuetext", name);

  // Like synced lyrics: the feature nearest the middle of the window is the bright line.
  const distance = (li) => {
    const box = li.getBoundingClientRect();
    return Math.abs(box.top + box.height / 2 - innerHeight / 2);
  };
  const now = lines.reduce((a, b) => (distance(b) < distance(a) ? b : a));
  for (const li of lines) li.classList.toggle("now", li === now);
};

let queued = false;
const queue = () => {
  if (queued) return;
  queued = true;
  requestAnimationFrame(() => { queued = false; sync(); });
};
addEventListener("scroll", queue, { passive: true });
addEventListener("resize", queue);

let playing = false;
const setPlaying = (on) => {
  playing = on;
  bar.classList.toggle("playing", on);
  $("play").setAttribute("aria-label", on ? "Stop scrolling" : "Scroll through the page");
};
const PIXELS_PER_SECOND = 170;
const start = () => {
  if (scrollY >= room() - 2) jump(0);
  setPlaying(true);
  let at = scrollY;
  let last = performance.now();
  const step = (time) => {
    if (!playing) return;
    at += ((time - last) / 1000) * PIXELS_PER_SECOND;
    last = time;
    jump(at);
    if (at >= room()) setPlaying(false);
    else requestAnimationFrame(step);
  };
  requestAnimationFrame(step);
};
$("play").addEventListener("click", () => (playing ? setPlaying(false) : start()));
for (const event of ["wheel", "touchstart", "keydown"]) {
  addEventListener(event, (e) => {
    if (playing && !$("play").contains(e.target)) setPlaying(false);
  }, { passive: true });
}

const go = (step) => {
  setPlaying(false);
  const target = tracks[Math.min(tracks.length - 1, Math.max(0, current() + step))];
  scrollTo({ top: top(target) - 32, behavior: still.matches ? "instant" : "smooth" });
};
$("prev").addEventListener("click", () => go(-1));
$("next").addEventListener("click", () => go(1));
seek.addEventListener("input", () => {
  setPlaying(false);
  jump((seek.value / 1000) * room());
});

list.classList.add("synced");
bar.hidden = false;
sync();
