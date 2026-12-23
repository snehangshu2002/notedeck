// App shortcuts pressed while a sandboxed note has the focus, reported to the app.
// This is the first script of the page, so it runs before anything in the note. A script of the
// note can send messages too, so each report carries a key that only the app and this file know:
// it is read from the script tag, which is removed at once, and never leaves this function except
// to the app's own window. For the same reason nothing here uses, after start-up, a function or
// property that the note could replace by then.
(function() {
  var me = document.currentScript;
  var KEY = me ? me.getAttribute("data-nd-key") : null;
  if (me) me.remove();
  if (!KEY) return;
  var app = window.top; // not `parent`: a note could show itself in a frame of its own
  var post = app.postMessage;
  var apply = Reflect.apply;
  var later = window.setTimeout;
  function getter(type, name) { return Object.getOwnPropertyDescriptor(type.prototype, name).get; }
  var K = KeyboardEvent;
  var key = getter(K, "key"), code = getter(K, "code"), ctrl = getter(K, "ctrlKey"), meta = getter(K, "metaKey"),
    shift = getter(K, "shiftKey"), alt = getter(K, "altKey"), repeat = getter(K, "repeat"),
    prevented = getter(Event, "defaultPrevented");
  function plain(k) { // no modifier needed
    // Every function key: the user can give a shortcut to any of them. Compared one by one, so
    // that nothing the note can replace is used.
    return k === "Escape" || k === "F1" || k === "F2" || k === "F3" || k === "F4" || k === "F5" || k === "F6" ||
      k === "F7" || k === "F8" || k === "F9" || k === "F10" || k === "F11" || k === "F12";
  }
  window.addEventListener("keydown", function(e) {
    if (!e.isTrusted) return; // made by a script; this property can't be replaced
    var k = apply(key, e, []), c = apply(ctrl, e, []) || apply(meta, e, []), a = apply(alt, e, []);
    if (k === "Control" || k === "Shift" || k === "Alt" || k === "Meta") return;
    if (!(c || a || plain(k)) || k === "Escape" && apply(repeat, e, [])) return;
    var msg = { nd: true, type: "key", secret: KEY, key: k, code: apply(code, e, []), ctrl: c, shift: apply(shift, e, []), alt: a };
    // After the page's own handlers: a key the note uses itself is not for the app.
    apply(later, window, [function() {
      if (!apply(prevented, e, [])) apply(post, app, [msg, "*"]);
    }, 0]);
  }, true);
})();
