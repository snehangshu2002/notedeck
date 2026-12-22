// Loaded only in the hidden print frame (export.rs of the UI). The page holds no note scripts;
// this opens the system print dialog once the page, its pictures and fonts are ready.
(function(){
  window.addEventListener("load", function() {
    var go = function() { setTimeout(function() { window.focus(); window.print(); }, 150); };
    if (document.fonts && document.fonts.ready) document.fonts.ready.then(go, go);
    else go();
  });
})();
