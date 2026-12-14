(function () {
  var root = document.documentElement;
  try {
    var rawTheme = localStorage.getItem('zblade.startup.theme.v1');
    if (rawTheme) {
      var theme = JSON.parse(rawTheme);
      if (theme && typeof theme === 'object') {
        if (theme.id) root.dataset.theme = theme.id;
        if (theme.appearance) root.style.colorScheme = theme.appearance;
        if (theme.bgApp) root.style.setProperty('--bg-app', theme.bgApp);
        if (theme.bgPanel) root.style.setProperty('--bg-panel', theme.bgPanel);
        if (theme.bgEditor) root.style.setProperty('--bg-editor', theme.bgEditor);
        if (theme.accentAi) root.style.setProperty('--accent-ai', theme.accentAi);
        if (theme.fgPrimary) root.style.setProperty('--fg-primary', theme.fgPrimary);
      }
    }
    var rawDisplay = localStorage.getItem('zblade.startup.display.v1');
    if (rawDisplay) {
      var display = JSON.parse(rawDisplay);
      if (display && typeof display.editorFontSize === 'number') {
        root.style.setProperty('--editor-content-font-size', display.editorFontSize + 'px');
        root.style.setProperty('--markdown-font-size', display.editorFontSize + 'px');
      }
      if (display && typeof display.chatFontSize === 'number') {
        root.style.setProperty('--chat-content-font-size', display.chatFontSize + 'px');
      }
    }
    var savedLang = (localStorage.getItem('i18nextLng') || navigator.language || 'en').trim().toLowerCase();
    var lang = savedLang.split('-')[0] === 'es' ? 'es' : 'en';
    root.lang = lang;
    window.__ZBLADE_INITIAL_LOCALE__ = {
      lang: lang,
      promise: fetch('/locales/' + lang + '/translation.json')
        .then(function (res) { return res.ok ? res.json() : null; })
        .catch(function () { return null; })
    };
  } catch {
    // Ignore storage/fetch failures before app mount; React contexts will fall back cleanly.
  }
})();
