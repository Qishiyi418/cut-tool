//! OCR line cleaning, intelligent prose/code line joining, and script-based language detection.

use cuttool_common::ipc::OcrLine;

/// Returns `true` if `c` is a CJK character that does not use inter-character spaces
/// (Han ideographs, Japanese Hiragana/Katakana, or CJK/fullwidth punctuation).
///
/// Note: Korean Hangul is intentionally excluded because Korean uses spaces between words.
#[inline]
pub fn is_spaceless_cjk(c: char) -> bool {
    is_han(c) || is_kana(c) || is_cjk_punctuation(c)
}

/// Returns `true` if `c` is a CJK Unified / Compatibility Ideograph (Han character).
#[inline]
pub fn is_han(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
            | 0x2CEB0..=0x2EBEF
            | 0x30000..=0x3134F
    )
}

/// Returns `true` if `c` is Japanese Hiragana or Katakana (including halfwidth Katakana).
#[inline]
pub fn is_kana(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x309F | 0x30A0..=0x30FF | 0x31F0..=0x31FF | 0xFF65..=0xFF9F
    )
}

/// Returns `true` if `c` is Korean Hangul (syllables or Jamo).
#[inline]
pub fn is_hangul(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF | 0xD7B0..=0xD7FF
    )
}

/// Returns `true` if `c` is CJK or fullwidth punctuation (excluding `\u{3000}` ideographic space).
#[inline]
pub fn is_cjk_punctuation(c: char) -> bool {
    matches!(
        c as u32,
        0x3001..=0x303F
            | 0xFE10..=0xFE1F
            | 0xFE30..=0xFE4F
            | 0xFF01..=0xFF0F
            | 0xFF1A..=0xFF20
            | 0xFF3B..=0xFF40
            | 0xFF5B..=0xFF64
            | 0x2014
            | 0x2018..=0x201F
            | 0x2026
    )
}

#[inline]
fn is_space_like(c: char) -> bool {
    matches!(c, ' ' | '\u{00A0}' | '\u{3000}')
}

/// Cleans a single recognized OCR text line:
/// - Strips spurious spaces (ASCII, NBSP, fullwidth `\u{3000}`) between adjacent CJK characters
///   (Han, Kana, and CJK punctuation).
/// - Preserves ASCII word spaces, English/code spacing, and leading code indentation.
/// - Trims trailing whitespace.
pub fn clean_line_text(raw: &str) -> String {
    let trimmed_end = raw.trim_end_matches(|c: char| c.is_whitespace());
    if trimmed_end.is_empty() {
        return String::new();
    }

    // Separate leading indentation so code indentation (`>= 2` ASCII spaces or `\t`) is preserved,
    // while stray single-space OCR jitter or leading whitespace before pure CJK prose is trimmed.
    let first_non_ws_byte = trimmed_end
        .char_indices()
        .find(|(_, c)| !c.is_whitespace())
        .map(|(idx, _)| idx)
        .unwrap_or(trimmed_end.len());

    let leading = &trimmed_end[..first_non_ws_byte];
    let body = &trimmed_end[first_non_ws_byte..];
    let first_body_char = body.chars().next();

    let keep_leading = !leading.is_empty()
        && first_body_char.is_some_and(|c| !is_spaceless_cjk(c))
        && (leading.contains('\t') || leading.chars().filter(|&c| c == ' ').count() >= 2);

    let mut out = String::with_capacity(trimmed_end.len());
    if keep_leading {
        for c in leading.chars() {
            if c == '\u{00A0}' {
                out.push(' ');
            } else {
                out.push(c);
            }
        }
    }

    let chars: Vec<char> = body.chars().collect();
    let mut i = 0usize;
    let mut last_emitted_non_space: Option<char> = None;

    while i < chars.len() {
        let c = chars[i];
        if is_space_like(c) {
            let run_start = i;
            while i < chars.len() && is_space_like(chars[i]) {
                i += 1;
            }
            let next_char = chars.get(i).copied();
            let between_cjk = last_emitted_non_space.is_some_and(is_spaceless_cjk)
                && next_char.is_some_and(is_spaceless_cjk);
            if !between_cjk {
                for &sp in &chars[run_start..i] {
                    if sp == '\u{00A0}' || sp == '\u{3000}' {
                        out.push(' ');
                    } else {
                        out.push(sp);
                    }
                }
            }
        } else if c == '\r' || c == '\n' {
            out.push(' ');
            i += 1;
        } else {
            out.push(c);
            last_emitted_non_space = Some(c);
            i += 1;
        }
    }

    out
}

/// Joins recognized OCR lines into coherent final text and detects the dominant language.
///
/// - Cleans spurious CJK spaces on every line.
/// - Rejoins hyphenated English line wraps (`"exam-"` + `"ple"` -> `"example"`).
/// - Joins wrapped prose lines while preserving hard breaks for code, lists, headings,
///   and paragraph spacing.
/// - Returns `(joined_text, detected_lang)` where `detected_lang` is one of
///   `"zh"`, `"en"`, `"ja"`, `"ko"`, or `"mixed"`.
pub fn postprocess_ocr_text(lines: &[OcrLine]) -> (String, String) {
    struct CleanedLine {
        text: String,
        bbox: [f32; 4],
    }

    let cleaned: Vec<CleanedLine> = lines
        .iter()
        .filter_map(|line| {
            let text = clean_line_text(&line.text);
            if text.trim().is_empty() {
                None
            } else {
                Some(CleanedLine {
                    text,
                    bbox: line.bbox,
                })
            }
        })
        .collect();

    if cleaned.is_empty() {
        return (String::new(), "en".to_string());
    }

    let max_right = cleaned
        .iter()
        .filter(|l| l.bbox[2] > 0.0 && l.bbox[3] > 0.0)
        .map(|l| l.bbox[0] + l.bbox[2])
        .fold(0.0_f32, f32::max);

    let mut joined = String::with_capacity(cleaned.iter().map(|l| l.text.len() + 1).sum());
    joined.push_str(&cleaned[0].text);

    for pair in cleaned.windows(2) {
        let prev = &pair[0];
        let curr = &pair[1];

        let has_geo = prev.bbox[3] > 0.0 && curr.bbox[3] > 0.0;
        let line_h = if has_geo {
            prev.bbox[3].min(curr.bbox[3]).max(1.0)
        } else {
            0.0
        };

        // 1. Check if `curr` sits on the same visual horizontal row as `prev`.
        if has_geo {
            let prev_y0 = prev.bbox[1];
            let prev_y1 = prev.bbox[1] + prev.bbox[3];
            let curr_y0 = curr.bbox[1];
            let curr_y1 = curr.bbox[1] + curr.bbox[3];
            let overlap = prev_y1.min(curr_y1) - prev_y0.max(curr_y0);
            let prev_right = prev.bbox[0] + prev.bbox[2];
            let horiz_gap = curr.bbox[0] - prev_right;

            if overlap >= 0.45 * line_h && horiz_gap >= -0.5 * line_h {
                let prev_last = prev.text.chars().last();
                let curr_first = curr.text.chars().next();
                if horiz_gap > 1.5 * line_h {
                    joined.push_str("  ");
                } else if prev_last.is_some_and(is_spaceless_cjk)
                    && curr_first.is_some_and(is_spaceless_cjk)
                {
                    // Adjacent CJK segments on the same line: join seamlessly.
                } else {
                    joined.push(' ');
                }
                joined.push_str(&curr.text);
                continue;
            }
        }

        // 2. Check for hard line-break triggers (code, lists, headings, paragraph spacing).
        let is_code_break = looks_like_code(&prev.text) || looks_like_code(&curr.text);
        let is_struct_break =
            starts_like_list_or_heading(&curr.text) || looks_like_heading(&prev.text);

        let is_spatial_paragraph_break = if has_geo {
            let prev_bottom = prev.bbox[1] + prev.bbox[3];
            let vert_gap = curr.bbox[1] - prev_bottom;
            let indent_jump = curr.bbox[0] - prev.bbox[0];
            let prev_right = prev.bbox[0] + prev.bbox[2];
            let short_line_end = max_right > 0.0
                && (max_right - prev_right) > 2.0 * line_h
                && ends_with_sentence_punct(&prev.text);
            vert_gap > 0.75 * line_h || indent_jump > 1.2 * line_h || short_line_end
        } else {
            false
        };

        if is_code_break || is_struct_break || is_spatial_paragraph_break {
            joined.push('\n');
            joined.push_str(&curr.text);
            continue;
        }

        // 3. English hyphenated word line-wrap: `"exam-"` + `"ple"` -> `"example"`.
        if is_hyphen_line_wrap(&prev.text, &curr.text) {
            if joined.ends_with('-') {
                joined.pop();
            }
            joined.push_str(curr.text.trim_start());
            continue;
        }

        // 4. Hard break after explicit sentence-final punctuation when not a mid-line wrap.
        if ends_with_hard_terminal(&prev.text) {
            joined.push('\n');
            joined.push_str(&curr.text);
            continue;
        }

        // 5. Join wrapped prose line.
        let prev_last = prev.text.chars().last();
        let curr_first = curr.text.chars().next();
        if prev_last.is_some_and(is_spaceless_cjk) && curr_first.is_some_and(is_spaceless_cjk) {
            joined.push_str(&curr.text);
        } else {
            joined.push(' ');
            joined.push_str(&curr.text);
        }
    }

    let lang = detect_language(&joined);
    (joined, lang)
}

/// Detects the dominant language of `text`, returning `"zh"`, `"en"`, `"ja"`, `"ko"`, or `"mixed"`.
pub fn detect_language(text: &str) -> String {
    let mut han = 0usize;
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut latin = 0usize;

    for c in text.chars() {
        if is_kana(c) {
            kana += 1;
        } else if is_hangul(c) {
            hangul += 1;
        } else if is_han(c) {
            han += 1;
        } else if c.is_ascii_alphabetic() || matches!(c as u32, 0x00C0..=0x024F) {
            latin += 1;
        }
    }

    let total = han + kana + hangul + latin;
    if total == 0 {
        return "en".to_string();
    }

    let total_f = total as f32;
    let latin_ratio = latin as f32 / total_f;

    // Japanese: presence of Hiragana/Katakana distinguishes Japanese from Chinese.
    if kana > 0 {
        let ja_ratio = (kana + han) as f32 / total_f;
        if ja_ratio >= 0.70 {
            return "ja".to_string();
        }
        if ja_ratio >= 0.30 && latin_ratio >= 0.30 {
            return "mixed".to_string();
        }
        if kana + han >= latin && kana + han >= hangul {
            return "ja".to_string();
        }
    }

    // Korean: presence of Hangul.
    if hangul > 0 {
        let ko_ratio = hangul as f32 / total_f;
        if ko_ratio >= 0.70 {
            return "ko".to_string();
        }
        if ko_ratio >= 0.30 && (latin_ratio >= 0.30 || (han as f32 / total_f) >= 0.30) {
            return "mixed".to_string();
        }
        if hangul >= latin && hangul >= han {
            return "ko".to_string();
        }
    }

    let zh_ratio = han as f32 / total_f;
    if zh_ratio >= 0.70 {
        "zh".to_string()
    } else if latin_ratio >= 0.70 {
        "en".to_string()
    } else if han > 0 && latin > 0 {
        "mixed".to_string()
    } else if han >= latin {
        "zh".to_string()
    } else {
        "en".to_string()
    }
}

/// Returns `true` when `prev` ends with an alphabetic ASCII char + `'-'` and `curr` starts
/// with a lowercase ASCII alphabetic char (e.g. `"exam-"` + `"ple"`).
fn is_hyphen_line_wrap(prev: &str, curr: &str) -> bool {
    let prev_trimmed = prev.trim_end();
    if !prev_trimmed.ends_with('-') {
        return false;
    }
    let before_hyphen = prev_trimmed[..prev_trimmed.len() - 1].chars().last();
    let curr_first = curr.trim_start().chars().next();

    before_hyphen.is_some_and(|c| c.is_ascii_alphabetic())
        && curr_first.is_some_and(|c| c.is_ascii_lowercase())
}

fn ends_with_sentence_punct(s: &str) -> bool {
    matches!(
        s.trim_end().chars().last(),
        Some('。' | '！' | '？' | '；' | '：' | '.' | '!' | '?' | ';' | ':')
    )
}

fn ends_with_hard_terminal(s: &str) -> bool {
    matches!(
        s.trim_end().chars().last(),
        Some('。' | '！' | '？' | '；' | '：' | '!' | '?' | ':')
    )
}

fn looks_like_code(line: &str) -> bool {
    // Indented lines (>= 2 leading spaces or tab) are strong code signals.
    if line.starts_with('\t') || line.starts_with("  ") {
        return true;
    }
    let t = line.trim();
    if t.is_empty() {
        return false;
    }
    // Common code tokens & syntax markers
    const CODE_TOKENS: &[&str] = &[
        "::",
        "->",
        "=>",
        "==",
        "!=",
        "<=",
        ">=",
        "&&",
        "||",
        "//",
        "/*",
        "*/",
        "#include",
        "#[",
        "fn ",
        "pub ",
        "let ",
        "const ",
        "struct ",
        "enum ",
        "impl ",
        "use ",
        "mod ",
        "def ",
        "class ",
        "import ",
        "from ",
        "return ",
        "async ",
        "await ",
        "function ",
        "var ",
        "public ",
        "private ",
        "static ",
        "SELECT ",
        "FROM ",
        "WHERE ",
    ];
    if CODE_TOKENS.iter().any(|tok| t.contains(tok)) {
        return true;
    }
    if t.ends_with('{')
        || t.ends_with('}')
        || t.ends_with(';')
        || t == "{"
        || t == "}"
        || t == ");"
        || t == "};"
    {
        return true;
    }
    // Bracket/symbol density check for expressions like `arr[i] = foo(x, y)`
    let symbol_count = t
        .chars()
        .filter(|c| {
            matches!(
                c,
                '{' | '}' | '[' | ']' | ';' | '=' | '<' | '>' | '\\' | '`'
            )
        })
        .count();
    symbol_count >= 2 && t.len() <= 120
}

fn starts_like_list_or_heading(line: &str) -> bool {
    let t = line.trim_start();
    if t.is_empty() {
        return false;
    }
    // Markdown headings, blockquotes, tables, bullets
    if t.starts_with("# ")
        || t.starts_with("## ")
        || t.starts_with("### ")
        || t.starts_with("- ")
        || t.starts_with("* ")
        || t.starts_with("+ ")
        || t.starts_with("• ")
        || t.starts_with("· ")
        || t.starts_with("> ")
        || t.starts_with("| ")
        || t.starts_with("[ ]")
        || t.starts_with("[x]")
        || t.starts_with("[X]")
    {
        return true;
    }

    // Numbered lists: "1. ", "2) ", "(1) ", "1、"
    let bytes = t.as_bytes();
    let digit_end = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if digit_end > 0 && digit_end <= 3 {
        let rest = &t[digit_end..];
        if rest.starts_with(". ")
            || rest.starts_with(") ")
            || rest.starts_with('、')
            || rest.starts_with('）')
        {
            return true;
        }
    }
    if t.starts_with('(') || t.starts_with('（') {
        let after_open = t.chars().skip(1).collect::<String>();
        let d_end = after_open
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if d_end > 0 && d_end <= 3 {
            let rest = &after_open[d_end..];
            if rest.starts_with(')') || rest.starts_with('）') {
                return true;
            }
        }
    }

    false
}

fn looks_like_heading(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("# ") || t.starts_with("## ") || t.starts_with("### ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> OcrLine {
        OcrLine {
            text: text.to_string(),
            bbox: [0.0; 4],
            polygon: [[0.0; 2]; 4],
            confidence: 0.99,
        }
    }

    fn line_at(text: &str, x: f32, y: f32, w: f32, h: f32) -> OcrLine {
        OcrLine {
            text: text.to_string(),
            bbox: [x, y, w, h],
            polygon: [[x, y], [x + w, y], [x + w, y + h], [x, y + h]],
            confidence: 0.99,
        }
    }

    #[test]
    fn removes_spurious_cjk_spaces_while_preserving_english_and_code() {
        assert_eq!(clean_line_text("你 好 ， 世 界 ！"), "你好，世界！");
        assert_eq!(clean_line_text("  你　好  世 界  "), "你好世界");
        assert_eq!(
            clean_line_text("使 用 Rust 编 写 代 码"),
            "使用 Rust 编写代码"
        );
        assert_eq!(
            clean_line_text("Hello world from Rust"),
            "Hello world from Rust"
        );
        assert_eq!(
            clean_line_text("    let value = compute(a, b);  "),
            "    let value = compute(a, b);"
        );
        // Korean preserves inter-word spaces
        assert_eq!(clean_line_text("안녕 하세요 세계"), "안녕 하세요 세계");
    }

    #[test]
    fn fixes_english_hyphenated_line_wraps_by_removing_hyphen() {
        let lines = vec![
            line("This is an exam-"),
            line("ple of hyphenated wrapping."),
        ];
        let (joined, lang) = postprocess_ocr_text(&lines);
        assert_eq!(joined, "This is an example of hyphenated wrapping.");
        assert_eq!(lang, "en");
    }

    #[test]
    fn joins_wrapped_cjk_prose_and_preserves_code_and_list_breaks() {
        let cjk_lines = vec![
            line_at("这 是 一 段 跨 行 的", 10.0, 10.0, 200.0, 24.0),
            line_at("中 文 正 文 内 容。", 10.0, 38.0, 180.0, 24.0),
            line_at("另 起 一 段 落。", 10.0, 96.0, 140.0, 24.0),
        ];
        let (joined, lang) = postprocess_ocr_text(&cjk_lines);
        assert_eq!(joined, "这是一段跨行的中文正文内容。\n另起一段落。");
        assert_eq!(lang, "zh");

        let code_lines = vec![
            line("fn main() {"),
            line("    println!(\"hello\");"),
            line("}"),
        ];
        let (code_joined, _) = postprocess_ocr_text(&code_lines);
        assert_eq!(code_joined, "fn main() {\n    println!(\"hello\");\n}");

        let list_lines = vec![
            line("# Summary"),
            line("- First item"),
            line("- Second item"),
        ];
        let (list_joined, _) = postprocess_ocr_text(&list_lines);
        assert_eq!(list_joined, "# Summary\n- First item\n- Second item");
    }

    #[test]
    fn detects_languages_accurately() {
        assert_eq!(detect_language("这是一段纯中文测试文本。"), "zh");
        assert_eq!(detect_language("Hello world, testing English OCR."), "en");
        assert_eq!(detect_language("こんにちは、世界！テストです。"), "ja");
        assert_eq!(detect_language("안녕하세요 세계 테스트입니다"), "ko");
        assert_eq!(detect_language("使用 Rust 和 DirectML 加速推理"), "mixed");
    }
}
