// Theme (a list, today Default and Classic) and mode (system, light, dark) are set before first paint, so the page never flashes the wrong one.
// The Settings button and its small dialog are built here, so every page gets the same one.
// The language too: /assets/i18n.js (loaded first) holds every catalogue; t() and tn() read the chosen one.
(function () {
  // Written in two parts: the page must hold no outside address as text; this is only a name the browser needs.
  const SVG_NS = "http" + "://www.w3.org/2000/svg";
  var root = document.documentElement;
  // To add a theme: one entry here and its tokens in app.css under :root[data-look="<id>"]. `id` is what the page and the browser keep;
  // the saved value of the first one is "modern", so choices saved before the rename keep working.
  var THEMES = [
    { id: "modern", name: "settings.theme_default", note: "settings.theme_default_note", preview: "m" },
    { id: "classic", name: "settings.theme_classic", note: "settings.theme_classic_note", preview: "c" },
  ];
  var MODES = [["system", "settings.mode_system"], ["light", "settings.mode_light"], ["dark", "settings.mode_dark"]];
  // Every catalogue the server sends, English first (i18n.js). A new language is a new catalogue on the server, nothing here.
  var TEXTS = window.CK_TEXTS;
  var LANGS = Object.keys(TEXTS);
  var lang = window.CK_LANG;
  root.lang = lang;
  // Static text of a page: data-t for the text, data-t-<attribute> for an attribute (aria-label, title, placeholder, alt).
  function translate(scope) {
    Array.prototype.forEach.call(scope.querySelectorAll("*"), function (node) {
      Array.prototype.forEach.call(node.attributes, function (attr) {
        if (attr.name === "data-t") node.textContent = t(attr.value);
        else if (attr.name.indexOf("data-t-") === 0) node.setAttribute(attr.name.slice(7), t(attr.value));
      });
    });
  }

  function known(id) { return THEMES.some(function (t) { return t.id === id; }); }
  function read(key) { try { return localStorage.getItem(key); } catch (error) { return null; } }
  function save(key, value) { try { localStorage.setItem(key, value); } catch (error) { /* the choice lasts until the page closes */ } }
  function forget(key) { try { localStorage.removeItem(key); } catch (error) { /* the choice lasts until the page closes */ } }
  function dark() { return window.matchMedia && matchMedia("(prefers-color-scheme: dark)").matches; }
  // Read once; a choice is kept here first, so it holds for this page even when storage refuses it.
  var stored = read("ck-mode");
  var savedTheme = read("ck-theme");
  var chosen = {
    look: known(savedTheme) ? savedTheme : THEMES[0].id,
    mode: stored === "dark" || stored === "light" ? stored : "system",
  };
  function look() { return chosen.look; }
  function mode() { return chosen.mode; }
  function resolvedMode() { return chosen.mode === "system" ? (dark() ? "dark" : "light") : chosen.mode; }
  function choose(name, key, value) {
    chosen[name] = value;
    if (value === "system") forget(key); else save(key, value);
  }
  function apply() { root.dataset.look = look(); root.dataset.mode = resolvedMode(); }
  apply();
  var media = window.matchMedia && matchMedia("(prefers-color-scheme: dark)");
  if (media) {
    var onMedia = function () { if (chosen.mode === "system") apply(); };
    if (media.addEventListener) media.addEventListener("change", onMedia);
    else if (media.addListener) media.addListener(onMedia);
  }

  function make(tag, className, text) {
    var node = document.createElement(tag);
    if (className) node.className = className;
    if (text) node.textContent = text;
    return node;
  }

  function icon(paths) {
    var svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("width", "16"); svg.setAttribute("height", "16"); svg.setAttribute("viewBox", "0 0 24 24"); svg.setAttribute("fill", "none");
    svg.setAttribute("stroke", "currentColor"); svg.setAttribute("stroke-width", "2"); svg.setAttribute("stroke-linecap", "round"); svg.setAttribute("stroke-linejoin", "round"); svg.setAttribute("aria-hidden", "true");
    paths.forEach(function (d) { var p = document.createElementNS(SVG_NS, "path"); p.setAttribute("d", d); svg.appendChild(p); });
    return svg;
  }
  function iconX() { return icon(["M18 6 6 18", "m6 6 12 12"]); }
  function iconCheck() { var c = icon(["M20 6 9 17l-5-5"]); c.setAttribute("class", "set-check"); return c; }

  function build(slot) {
    var wrap = make("span", "set-wrap");
    var button = make("button", "btn sm set-btn");
    var icon = document.createElementNS(SVG_NS, "svg");
    icon.setAttribute("width", "16"); icon.setAttribute("height", "16"); icon.setAttribute("viewBox", "0 0 24 24"); icon.setAttribute("fill", "none");
    icon.setAttribute("stroke", "currentColor"); icon.setAttribute("stroke-width", "2"); icon.setAttribute("stroke-linecap", "round"); icon.setAttribute("aria-hidden", "true");
    var gear = document.createElementNS(SVG_NS, "path");
    gear.setAttribute("d", "M12 2v3M12 19v3M2 12h3M19 12h3M4.9 4.9l2.1 2.1M17 17l2.1 2.1M4.9 19.1 7 17M17 7l2.1-2.1");
    var hub = document.createElementNS(SVG_NS, "circle");
    hub.setAttribute("cx", "12"); hub.setAttribute("cy", "12"); hub.setAttribute("r", "3");
    icon.appendChild(hub); icon.appendChild(gear); button.appendChild(icon); var label = make("span", "set-label"); label.textContent = t("settings.button"); button.appendChild(label); button.setAttribute("aria-label", t("settings.button")); button.title = t("settings.button");
    button.type = "button";
    button.setAttribute("aria-haspopup", "dialog");
    button.setAttribute("aria-expanded", "false");
    var panel = null, scrim = null, leaving = false;

    // The dialog leaves in 160 ms (scale and fade); the timer is for a hidden tab, where no animation event comes.
    function close(refocus) {
      if (!panel || leaving) return;
      leaving = true;
      button.setAttribute("aria-expanded", "false");
      document.removeEventListener("keydown", onKey);
      document.removeEventListener("click", onOutside, true);
      var gone = function () { if (!scrim) return; scrim.remove(); panel = scrim = null; leaving = false; if (refocus) button.focus(); };
      if (window.matchMedia && matchMedia("(prefers-reduced-motion: reduce)").matches) { gone(); return; }
      scrim.classList.add("is-closing");
      scrim.addEventListener("animationend", gone, { once: true });
      setTimeout(gone, 300);
    }
    function onKey(event) {
      if (event.key === "Escape") { close(true); return; }
      if (event.key !== "Tab") return;
      // The overlay hides the page from the pointer, so keep Tab inside the dialog as well.
      var items = panel.querySelectorAll("button");
      var first = items[0], last = items[items.length - 1];
      if (!panel.contains(document.activeElement)) { event.preventDefault(); first.focus(); }
      else if (event.shiftKey && document.activeElement === first) { event.preventDefault(); last.focus(); }
      else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first.focus(); }
    }
    function onOutside(event) { if (panel && !panel.contains(event.target) && !button.contains(event.target)) close(true); }

    // Plain radios: choosing one swaps the tokens at once and moves the ring; nothing is drawn again, so nothing replays.
    function radio(group, value, on, pick) {
      var item = make("button", group === "theme" ? "set-row" : "set-seg-btn");
      item.type = "button";
      item.setAttribute("role", "radio");
      item.setAttribute("aria-checked", String(on));
      item.dataset.group = group;
      item.dataset.value = value;
      item.tabIndex = on ? 0 : -1;
      item.addEventListener("click", pick);
      return item;
    }
    function sync() {
      Array.prototype.forEach.call(panel.querySelectorAll("[role='radio']"), function (item) {
        var group = item.dataset.group;
        var on = item.dataset.value === (group === "theme" ? look() : group === "lang" ? lang : mode());
        item.setAttribute("aria-checked", String(on));
        item.tabIndex = on ? 0 : -1;
      });
    }
    function arrows(event) {
      var keys = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 };
      if (!keys[event.key]) return;
      var items = Array.prototype.slice.call(event.currentTarget.querySelectorAll("[role='radio']"));
      var next = items[(items.indexOf(document.activeElement) + keys[event.key] + items.length) % items.length];
      event.preventDefault();
      next.focus();
      // A language is chosen with Enter or Space: choosing one reloads the page, so arrows only move.
      if (next.dataset.group !== "lang") next.click();
    }

    function draw() {
      panel = make("div", "set-panel");
      panel.setAttribute("role", "dialog");
      panel.setAttribute("aria-modal", "true");
      panel.setAttribute("aria-labelledby", "set-title");
      var head = make("div", "set-head");
      var title = make("h2", "", t("settings.title"));
      title.id = "set-title";
      head.appendChild(title);
      var x = make("button", "set-x");
      x.type = "button";
      x.setAttribute("aria-label", t("common.close"));
      x.title = t("common.close");
      x.appendChild(iconX());
      x.addEventListener("click", function () { close(true); });
      head.appendChild(x);
      var body = make("div", "set-body");
      body.appendChild(make("h3", "", t("settings.theme")));
      var list = make("div", "set-list");
      list.setAttribute("role", "radiogroup");
      list.setAttribute("aria-label", t("settings.theme"));
      list.addEventListener("keydown", arrows);
      THEMES.forEach(function (theme) {
        var item = radio("theme", theme.id, look() === theme.id, function () { choose("look", "ck-theme", theme.id); apply(); sync(); });
        var prev = make("span", "set-prev " + theme.preview);
        prev.appendChild(make("i")); prev.appendChild(make("i"));
        var text = make("span", "set-text");
        text.appendChild(make("b", "", t(theme.name)));
        text.appendChild(make("span", "", t(theme.note)));
        item.appendChild(prev); item.appendChild(text); item.appendChild(iconCheck());
        list.appendChild(item);
      });
      body.appendChild(list);
      body.appendChild(make("h3", "", t("settings.mode")));
      var seg = make("div", "set-seg");
      seg.setAttribute("role", "radiogroup");
      seg.setAttribute("aria-label", t("settings.mode"));
      seg.addEventListener("keydown", arrows);
      MODES.forEach(function (m) {
        var item = radio("mode", m[0], mode() === m[0], function () { choose("mode", "ck-mode", m[0]); apply(); sync(); });
        item.textContent = t(m[1]);
        seg.appendChild(item);
      });
      body.appendChild(seg);
      body.appendChild(make("h3", "", t("settings.language")));
      var langs = make("div", "set-seg");
      langs.setAttribute("role", "radiogroup");
      langs.setAttribute("aria-label", t("settings.language"));
      langs.addEventListener("keydown", arrows);
      LANGS.forEach(function (id) {
        // The page is drawn again in the new language; every text is read once, when drawn.
        var item = radio("lang", id, lang === id, function () {
          if (id === lang) return;
          document.cookie = "ck_lang=" + id + "; Path=/; Max-Age=31536000; SameSite=Lax" + (location.protocol === "https:" ? "; Secure" : "");
          location.reload();
        });
        // Each language by its own name, in its own language.
        item.textContent = TEXTS[id]["lang.name"];
        item.lang = id;
        langs.appendChild(item);
      });
      body.appendChild(langs);
      var foot = make("div", "set-foot");
      var done = make("button", "set-done", t("common.done"));
      done.type = "button";
      done.addEventListener("click", function () { close(true); });
      foot.appendChild(done);
      panel.appendChild(head); panel.appendChild(body); panel.appendChild(foot);
      scrim = make("div", "set-scrim");
      scrim.appendChild(panel);
      document.body.appendChild(scrim); // body, not the sidebar: its backdrop-filter would trap a fixed overlay
    }

    button.addEventListener("click", function () {
      if (panel) { close(true); return; }
      draw();
      button.setAttribute("aria-expanded", "true");
      document.addEventListener("keydown", onKey);
      document.addEventListener("click", onOutside, true);
      panel.querySelector("[aria-checked='true']").focus();
    });
    wrap.appendChild(button);
    slot.replaceWith(wrap);
  }

  document.addEventListener("DOMContentLoaded", function () {
    translate(document);
    Array.prototype.forEach.call(document.querySelectorAll("[data-settings]"), build);
  });
})();
