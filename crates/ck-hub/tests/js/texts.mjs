// The page's t() and tn() as globals, reading the English catalogue the way /assets/i18n.js does.
import { readFileSync } from "node:fs";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const en = JSON.parse(read("../../src/page/i18n/en.json"));
Object.assign(globalThis, new Function("document", "CK_TEXTS", read("../../src/page/i18n.js") + "\nreturn { CK_LANG, CK_LOCALE, t, tn };")({ cookie: "" }, { en }));
