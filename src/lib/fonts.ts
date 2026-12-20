const jp = ["Yu Gothic UI", "Meiryo UI"];
const tc = "Microsoft JhengHei UI";
const sc = "Microsoft YaHei UI";

export const recommendedFonts = [
  ...jp, "BIZ UDPGothic", "Noto Sans JP", "Sarasa Gothic J",
  tc, "Noto Sans TC", sc, "Noto Sans SC",
];

export function fontStack(language = "en", family = "", applyAll = false): string {
  const cjk = language === "zh_TW" ? [tc, ...jp, sc]
    : language === "zh_CN" ? [sc, ...jp, tc] : [...jp, tc, sc];
  const names = ["Segoe UI"];
  if (family) {
    if (applyAll) names.unshift(family);
    else names.push(family);
  }
  const quoted = [...names, ...cjk].map((name) =>
    '"' + name.replace(/["\\\x00-\x1f\x7f]/g, (c) => "\\" + c.charCodeAt(0).toString(16) + " ") + '"'
  );
  return [...quoted, "sans-serif"].join(", ");
}

// UTF-8 and unknown codepages inherit the app stack.
export const dialogueFonts: Partial<Record<number, string>> = {
  932: fontStack("en"),
  950: fontStack("zh_TW"),
  936: fontStack("zh_CN"),
};
