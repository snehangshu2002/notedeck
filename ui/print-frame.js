// Loaded only in the hidden print frame (export.rs of the UI). The page holds no note scripts;
// this opens the system print dialog once the page, its pictures and fonts are ready, and
// tells the app when the dialog is closed, so that the frame can go.
(function(){
  var TOKEN = document.currentScript && document.currentScript.getAttribute("data-nd-token");
  // WebKitGTK ignores `break-after: avoid`, which would leave a heading alone at the foot of a
  // page: put it in one unbreakable block with what follows. A tall follower is left as it is.
  var keepHeadings = function() {
    var heading = /^H[1-6]$/;
    Array.prototype.forEach.call(document.body.querySelectorAll("h1,h2,h3,h4,h5,h6"), function(h) {
      if (!h.parentNode || (h.parentNode.className === "nd-keep")) return;
      var group = [h], next = h.nextElementSibling;
      while (next && heading.test(next.tagName)) { group.push(next); next = next.nextElementSibling; }
      if (!next) return;
      group.push(next);
      if (next.getBoundingClientRect().bottom - h.getBoundingClientRect().top > 400) return;
      var box = document.createElement("div");
      box.className = "nd-keep";
      box.style.breakInside = "avoid";
      h.parentNode.insertBefore(box, h);
      group.forEach(function(el) { box.appendChild(el); });
    });
  };
  window.addEventListener("load", function() {
    var go = function() {
      keepHeadings();
      setTimeout(function() {
        window.focus();
        try { window.print(); }
        finally { window.parent.postMessage({ nd: true, type: "printed", token: TOKEN }, "*"); }
      }, 150);
    };
    if (document.fonts && document.fonts.ready) document.fonts.ready.then(go, go);
    else go();
  });
})();
