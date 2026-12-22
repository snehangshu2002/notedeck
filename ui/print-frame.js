// Loaded only in the hidden print frame (export.rs of the UI). The page holds no note scripts;
// this opens the system print dialog once the page, its pictures and fonts are ready, and
// tells the app when the dialog is closed, so that the frame can go.
(function(){
  var TOKEN = document.currentScript && document.currentScript.getAttribute("data-nd-token");
  window.addEventListener("load", function() {
    var go = function() {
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
