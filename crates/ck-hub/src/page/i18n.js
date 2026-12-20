// The page's texts in the chosen language. Served as /assets/i18n.js, after every catalogue (CK_TEXTS), before theme.js.
// A cookie, not localStorage: the server reads it too, to answer in the same language.
var CK_LANG = (function () {
  var code = (document.cookie.match(/(?:^|; )ck_lang=([a-z]{2,3})(?:;|$)/) || [])[1];
  return code && Object.prototype.hasOwnProperty.call(CK_TEXTS, code) ? code : "en";
})();
var CK_LOCALE = CK_TEXTS[CK_LANG]["lang.locale"];
// A missing key shows English, then the key itself; the catalogue test keeps both from happening.
function t(key, vars) {
  var text = CK_TEXTS[CK_LANG][key];
  if (text == null) text = CK_TEXTS.en[key];
  if (text == null) text = key;
  return vars ? text.replace(/\{(\w+)\}/g, function (all, name) { return name in vars ? String(vars[name]) : all; }) : text;
}
// Counted text: `key.one`, `key.few`, `key.other`, picked by the language's own plural rules; {n} is the count.
var ckPlural = new Intl.PluralRules(CK_LOCALE);
function tn(key, n, vars) {
  var form = key + "." + ckPlural.select(n);
  var all = { n: n.toLocaleString(CK_LOCALE) };
  for (var name in vars || {}) all[name] = vars[name];
  return t(CK_TEXTS[CK_LANG][form] != null ? form : key + ".other", all);
}
