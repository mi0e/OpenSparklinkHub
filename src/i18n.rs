//! 界面翻译：以中文原文为键，译文在 lang 目录，每行一条 `中文=译文`。界面语言跟随 Windows 显示语言，没有译文的语言显示英文。
use crate::{I18n, Widget};
use slint::{ComponentHandle, Model};
use std::{collections::HashMap, fmt::Display, sync::LazyLock};
use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;

const EN: &str = include_str!("../lang/en.txt");
const JA: &str = include_str!("../lang/ja.txt");
const KO: &str = include_str!("../lang/ko.txt");

static TABLE: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    // 低 10 位是主语言；测试固定用中文，不受系统语言影响
    parse(match unsafe { GetUserDefaultUILanguage() } & 0x3FF {
        _ if cfg!(test) => "",
        0x04 => "",
        0x11 => JA,
        0x12 => KO,
        _ => EN,
    })
});

fn parse(text: &str) -> HashMap<String, String> {
    let unescape = |s: &str| s.replace("\\n", "\n");
    text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (unescape(k), unescape(v))).collect()
}

pub fn tr(text: &str) -> &str {
    TABLE.get(text).map_or(text, String::as_str)
}

/// 翻译后把 `{}` 依次换成 `args`；语序不同的译文可以用 `{0}`、`{1}` 指定是第几个。
pub fn fill(text: &str, args: &[&dyn Display]) -> String {
    format(tr(text), args)
}

fn format(mut text: &str, args: &[&dyn Display]) -> String {
    let (mut out, mut next) = (String::new(), 0);
    while let Some((before, (index, after))) = text.split_once('{').and_then(|(b, rest)| Some((b, rest.split_once('}')?))) {
        out += before;
        if let Some(arg) = args.get(index.parse().unwrap_or(next)) { out += &arg.to_string() }
        next += 1;
        text = after;
    }
    out + text
}

pub fn bind(w: &Widget) {
    let ui = w.global::<I18n>();
    ui.on_tr(|text| tr(&text).into());
    ui.on_fill(|text, args| {
        let args: Vec<_> = args.iter().collect();
        fill(&text, &args.iter().map(|a| a as &dyn Display).collect::<Vec<_>>()).into()
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashSet, fs};

    #[test]
    fn fills_placeholders() {
        assert_eq!(format("已用 {} / {} 个动作", &[&"{}", &960]), "已用 {} / 960 个动作");
        assert_eq!(format("{1} before {0}", &[&"a", &"b"]), "b before a");
    }

    /// 源码里每个含汉字的字符串在每种语言里都要有译文，且参数一个不少。
    #[test]
    fn every_string_is_translated() {
        let han = |s: &str| s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
        // 界面字体也按语言替换，英文沿用中文的字体
        let font = "Microsoft YaHei UI";
        let mut keys = HashSet::new();
        for file in ["src", "ui"].into_iter().flat_map(|dir| fs::read_dir(dir).unwrap()) {
            let path = file.unwrap().path();
            if path.ends_with("i18n.rs") { continue }
            let text = fs::read_to_string(&path).unwrap();
            let code = text.split("#[cfg(test)]").next().unwrap();
            // expect 和断言只给开发者看
            for line in code.lines().filter(|l| !l.trim().starts_with("//") && !l.contains(".expect(") && !l.contains("debug_assert")) {
                let line = line.replace("\\\"", "");
                keys.extend(line.split('"').skip(1).step_by(2).filter(|s| han(s)).map(|s| s.replace("\\n", "\n")));
            }
        }
        assert!(keys.len() > 200);
        for (lang, text) in [("en", EN), ("ja", JA), ("ko", KO)] {
            let table = parse(text);
            let missing: Vec<_> = keys.iter().filter(|k| table.get(*k).is_none_or(String::is_empty)).collect();
            assert!(missing.is_empty(), "{lang} 缺少译文：{missing:#?}");
            let unused: Vec<_> = table.keys().filter(|k| !keys.contains(*k) && *k != font).collect();
            assert!(unused.is_empty(), "{lang} 有多余的译文：{unused:#?}");
            assert_eq!(text.lines().filter(|l| !l.is_empty()).count(), table.len(), "{lang} 有重复或格式不对的行");
            for (zh, translated) in &table {
                assert!(lang == "ja" || !han(translated), "{lang} 没有翻译：{translated}");
                // 每个参数恰好出现一次
                let args: Vec<_> = (0..zh.matches("{}").count()).map(|i| format!("<{i}>")).collect();
                let filled = format(translated, &args.iter().map(|a| a as &dyn Display).collect::<Vec<_>>());
                assert!(args.iter().all(|a| filled.matches(a.as_str()).count() == 1), "{lang} 的参数不对：{translated}");
                assert_eq!(translated.matches('{').count(), args.len(), "{lang} 的参数不对：{translated}");
            }
        }
    }
}
