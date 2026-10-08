//! Turns a dictionary definition into HTML for display via
//! `NSAttributedString(html:)`:
//!
//! - line 1: headword (large, pink) | pronunciation | 分節/syllable break
//! - line 2: 変化/inflection forms
//! - the definition text is pink, structure (part-of-speech headings, sense
//!   numbers) green, and everything supporting it gray: bracketed asides,
//!   examples, 補 notes, field tags, pronunciation, inflections
//! - レベル, ＠, 頻度 are dropped entirely
//! - the body is laid out the way the web edition of 英辞郎 shows an entry:
//!   a heading per group+part-of-speech ("1他動", light green), its senses
//!   numbered beneath it, each example sentence on its own line, 補 notes
//!   as ◆, and field tags in 《》 ("コ" -> "《コ》")
//!
//! Two independent renderers produce that same look:
//!
//! - [`markup`] parses `DCSCopyDefinitionMarkup`'s structured (X)HTML,
//!   reading real per-sense tags (`<span class="m4">`) - the primary path,
//!   used whenever `dcs::lookup_all` managed to fetch markup for an entry.
//! - everything below (`single_entry_html`, `body_html`, `parse_senses`,
//!   `match_sense_marker`, ...) instead re-derives the same structure from
//!   `DCSCopyTextDefinition`'s flattened plain text, by pattern-matching a
//!   closed whitelist of known category strings - the fallback for
//!   whatever the markup path can't handle (a markup fetch that came back
//!   empty, or a dictionary whose markup uses a class vocabulary this
//!   module doesn't recognize). This is also why the whitelist is worth
//!   keeping current: `scan_unknown_markers`/`--scan-markers` sweep a word
//!   list for a category it doesn't know about, the same way "定"/"不"/
//!   "連結"/"映画" were found and fixed before the markup path existed.
//!   Eijiro-style dictionaries concatenate senses with no separator at all
//!   (`...市場市名-2...`), so in this fallback path markers are found by
//!   literal pattern matching through the running text, not by splitting
//!   on a delimiter.

/// Labels bounding header field values, in the fixed order Eijiro-style
/// dictionaries emit them. `複`/`動`/etc. right after `変化` are *not*
/// listed here - they're part of 変化's own value ("変化 複 laterals"),
/// not a separate field.
const HEADER_LABELS: &[&str] = &["レベル", "発音", "＠", "変化", "分節", "同音異義語"];
const SENSE_MARKERS_2CHAR: &[&str] = &[
    "自動", "他動", "代名", "接続", "間投", "助動", "接頭", "接尾", "人名", "地名",
    "連結", "映画",
];
// "定" and "不" are 定冠詞/不定冠詞 - "the" and "a"/"an" each get their own
// part-of-speech category in Eijiro-style dictionaries, distinct from
// "冠" (articles in general).
const SENSE_MARKERS_1CHAR: &[&str] = &["名", "形", "動", "副", "前", "冠", "定", "不", "略"];
const FREQ_LABEL: &str = "頻度";

// The colors below are placeholders, swapped for the current scheme's by
// [`themed`] right before the popup renders - so HTML built (and cached) on
// the worker thread stays valid when the system switches between light and
// dark, or the colors are changed in the settings.

/// Headword and the definition text proper (`Scheme::headword`).
const PINK: &str = "@@pda:head@@";
/// Structure: part-of-speech headings and sense numbers
/// (`Scheme::structure`).
const SENSE_GREEN: &str = "@@pda:structure@@";
/// Everything supporting: pronunciation, inflections, bracketed asides,
/// examples, 補 notes, field tags, cross-references (`Scheme::text`).
const GRAY: &str = "@@pda:text@@";
/// Something the user has to act on: a missing permission, a dictionary
/// that isn't installed. Fixed per appearance rather than configurable.
const WARN: &str = "@@pda:warn@@";
/// Divider lines between entries. Also fixed per appearance.
const RULE: &str = "@@pda:rule@@";

/// Fills in the color placeholders in `html` with `scheme`'s colors.
pub fn themed(html: &str, scheme: &crate::config::Scheme, dark: bool) -> String {
    let (warn, rule) = if dark {
        ("#FF9A9A", "#444444")
    } else {
        ("#D0302F", "#CCCCCC")
    };
    html.replace(PINK, &scheme.headword)
        .replace(SENSE_GREEN, &scheme.structure)
        .replace(GRAY, &scheme.text)
        .replace(WARN, warn)
        .replace(RULE, rule)
}
/// Text sizes, derived from the configured base size.
fn sizes() -> (f64, f64, f64) {
    let base = crate::config::get().font_size;
    (base, base + 1.0, base + 7.0)
}

/// Renders one or more entries - as returned by `dcs::lookup_all` - stacked
/// with a divider between them, the way Mouse Dictionary shows every
/// phrase/word that resolved for a hover rather than just the longest
/// match. Each entry renders from its structured markup when one was
/// fetched and actually parses into at least one sense (`markup::render`);
/// otherwise it falls back to the plain-text heuristic parse below, which
/// stays here as a safety net for whatever markup can't handle - a dictionary
/// whose own markup uses a class vocabulary this module doesn't recognize,
/// or a lookup where the markup fetch itself came back empty.
pub fn to_badged_html(entries: &[crate::dcs::Entry]) -> String {
    // Deduped per rendered card, not per `dcs::Entry`: a single entry's
    // markup can itself expand into more than one card (see
    // `markup::render_groups`), and - more importantly - two *different*
    // entries can each expand into a card that turns out to be the exact
    // same one (see `render_groups`'s own doc comment for how "willed" and
    // "will" both end up pulling in the same "will" verb card). Checking
    // here, across every card from every entry, is what actually catches
    // that; `dcs::lookup_all`'s own dedup only compares each entry's whole
    // markup blob against another's, which two fetches with genuinely
    // different sibling homographs can both slip past.
    let mut seen = std::collections::HashSet::new();
    let mut parts: Vec<String> = Vec::new();
    for (h, d, markup) in entries {
        match markup.as_deref().and_then(|m| markup::render_groups(h, m)) {
            Some(groups) => {
                for (key, html) in groups {
                    if seen.insert(key) {
                        parts.push(html);
                    }
                }
            }
            None => {
                let mut key: Vec<char> = d.chars().collect();
                key.sort_unstable();
                if seen.insert(key.into_iter().collect::<String>()) {
                    parts.push(single_entry_html(h, d));
                }
            }
        }
    }
    wrap(&parts.join("<hr style=\"border:none;border-top:1px solid @@pda:rule@@;margin:10px 0;\">"))
}

fn single_entry_html(headword: &str, definition: &str) -> String {
    // DCSCopyTextDefinition always repeats a headword as its own first line
    // before the real content ("lateral\nレベル 12、..."), but it's the
    // dictionary's own *canonical* form, not necessarily the string we
    // queried with: DCS's native inflection matching can resolve a query
    // like "blinked" to the canonical entry "blink" (so the echoed line is
    // "blink"), and a case-insensitive match on "Nothing" echoes the
    // dictionary's own lowercase "nothing". Comparing that echoed line
    // against our own `headword` (the substring *our* query resolved to)
    // then fails to match and the echo line - along with the real
    // レベル/発音/... header on the *next* line - gets left in as if it
    // were body text, since header scanning only looks at the text's own
    // first line. So the first line is taken unconditionally, and since it
    // *is* the dictionary's own headword, it's also what titles the entry:
    // hovering "conditions" shows "condition", the form actually defined.
    let (headword, definition) = match definition.split_once('\n') {
        Some((echoed, rest)) if !echoed.trim().is_empty() => (echoed.trim(), rest),
        _ => (headword, definition),
    };
    let chars: Vec<char> = definition.chars().collect();

    let (fields, header_end) = scan_header_fields(&chars);
    let field_value = |label: &str| -> Option<String> {
        fields
            .iter()
            .find(|(l, ..)| *l == label)
            .map(|(_, value_start, value_end)| {
                chars[*value_start..*value_end]
                    .iter()
                    .collect::<String>()
                    .trim_matches(|c: char| c == '、' || c == '！' || c.is_whitespace())
                    .to_string()
            })
            .filter(|v| !v.is_empty())
    };

    let (_body_size, medium_size, head_size) = sizes();
    let mut line1_parts = vec![format!(
        "<span style=\"font-size:{head_size}px;font-weight:600;color:{PINK};\">{}</span>",
        escape(headword)
    )];
    for label in ["発音", "分節"] {
        if let Some(v) = field_value(label) {
            line1_parts.push(format!(
                "<span style=\"font-size:{medium_size}px;color:{GRAY};\">{}</span>",
                escape(&v)
            ));
        }
    }
    let line1 = format!(
        "<div>{}</div>",
        line1_parts.join(&format!(" <span style=\"color:{GRAY};\">|</span> "))
    );

    let line2 = field_value("変化").map(|v| {
        format!(
            "<div style=\"font-size:{medium_size}px;color:{GRAY};margin-top:2px;\">{}</div>",
            escape(&v)
        )
    });

    let body: String = chars[header_end..].iter().collect();
    let body_html = body_html(&body);

    let mut html = String::new();
    html.push_str(&line1);
    if let Some(l2) = line2 {
        html.push_str(&l2);
    }
    html.push_str(&format!("<div style=\"margin-top:8px;\">{body_html}</div>"));
    html
}

/// Wraps a plain (non-definition) message - "no word here", "no
/// dictionary entry for ..." - in the same styling, no badges.
pub fn plain_html(text: &str) -> String {
    wrap(&escape(text))
}

/// A problem the user has to fix (a missing permission) rather than a
/// definition, so it reads as a warning instead of as a failed lookup.
pub fn warning_html(title: &str, lines: &[&str]) -> String {
    let (_, medium, _) = sizes();
    let mut inner = format!(
        "<div style=\"font-size:{medium:.0}px;color:{WARN};\">{}</div>",
        escape(title)
    );
    for line in lines {
        inner.push_str(&format!(
            "<div style=\"margin-top:4px;\">{}</div>",
            escape(line)
        ));
    }
    wrap(&inner)
}

/// Debug mode: puts a `label: value` status block above the body of
/// `html` (a document this module produced), so what the app currently
/// thinks is going on is visible next to what it managed to look up. A row
/// flagged as a problem is coloured so it stands out from the rest.
pub fn with_debug_status(rows: &[(&str, String, bool)], html: &str) -> String {
    let (body_size, ..) = sizes();
    let mut block = format!(
        "<div style=\"font-size:{:.0}px;color:{GRAY};\">",
        (body_size - 1.0).max(9.0)
    );
    for (label, value, problem) in rows {
        block.push_str(&format!(
            "<div><span style=\"color:{SENSE_GREEN};\">{}</span>&nbsp;\
             <span style=\"color:{};\">{}</span></div>",
            escape(label),
            if *problem { WARN } else { GRAY },
            escape(value)
        ));
    }
    block.push_str("</div><hr style=\"border:none;border-top:1px solid @@pda:rule@@;margin:6px 0;\">");
    // `wrap` always opens the document with a literal `<body>`.
    match html.split_once("<body>") {
        Some((head, rest)) => format!("{head}<body>{block}{rest}"),
        None => wrap(&block),
    }
}

fn wrap(inner: &str) -> String {
    let (body_size, ..) = sizes();
    // NSAttributedString's HTML importer defaults to Latin-1 and mangles
    // every non-ASCII byte unless the document declares UTF-8 itself -
    // needs the full <html><head> shell to be honored, a bare meta tag on
    // a div is not enough.
    format!(
        "<html><head><meta charset=\"utf-8\"></head><body>\
         <div style=\"font-size:{body_size}px;\
         color:{GRAY};\">{inner}</div></body></html>"
    )
}

/// Scans the header - always the definition's first line, e.g.
/// "レベル 2、発音 əhéd、＠ アヘドゥ、分節 a・head" - for a contiguous run of
/// [`HEADER_LABELS`] fields starting at position 0, each separated by `、`.
/// Returns the matched `(label, value_start, value_end)` triples plus the
/// body's start offset (right after the header line's `\n`, or `0` if no
/// header field was found at all - e.g. a proper-noun or single-sense entry
/// that has no レベル/発音/... line and goes straight into its content).
///
/// Scanning is bounded to the first line and stops the moment a position
/// doesn't match a known label: earlier revisions instead searched for the
/// first sense marker or 頻度 anywhere in the *whole* text to bound the
/// scan, which silently dropped the entire body for any entry with no
/// numbered sense marker (a plain "1 ...2...3..." enumeration, or an
/// unnumbered single-sense entry) - the bound would land at the very end
/// (or not move at all), so the labels + values were captured as "header"
/// but nothing was left as body.
fn scan_header_fields(chars: &[char]) -> (Vec<(&'static str, usize, usize)>, usize) {
    let line_end = chars.iter().position(|&c| c == '\n').unwrap_or(chars.len());
    let mut fields: Vec<(&'static str, usize, usize)> = Vec::new();
    let mut i = 0usize;
    loop {
        // A word with several meaning groups gives each its own header on
        // the same line, numbered: "1 レベル 1、発音 híː、＠ ヒー2 発音 heɪ"
        // for "he". Skipping that leading group number lets the first
        // group's fields parse; without it nothing matched at all and the
        // whole header line was left in the body.
        while i < line_end
            && (chars[i] == '、' || chars[i].is_whitespace() || chars[i].is_ascii_digit())
        {
            i += 1;
        }
        if i >= line_end {
            break;
        }
        let Some(label) = HEADER_LABELS.iter().find(|l| matches_at(chars, i, l)) else {
            break;
        };
        i += label.chars().count();
        let value_start = i;
        while i < line_end {
            if chars[i] == '、' {
                let mut k = i + 1;
                while k < line_end && chars[k].is_whitespace() {
                    k += 1;
                }
                if HEADER_LABELS.iter().any(|l| matches_at(chars, k, l)) {
                    break;
                }
            }
            i += 1;
        }
        fields.push((*label, value_start, i));
    }
    let header_end = if fields.is_empty() {
        0
    } else {
        (line_end + 1).min(chars.len())
    };
    (fields, header_end)
}

/// One sense of an entry: its `1-他動-1`-style marker split into parts,
/// plus the text up to the next marker.
struct Sense {
    /// Top-level meaning group, for words that have more than one ("1").
    group: Option<String>,
    /// Part of speech ("他動"); absent for a plain "1 ...2...3..."
    /// enumeration, and for any text before the first marker.
    category: Option<String>,
    /// Sense number within its group and category.
    number: Option<String>,
    text: String,
}

/// Splits the body into senses, dropping everything from the first 頻度 on.
fn parse_senses(text: &str) -> Vec<Sense> {
    let chars: Vec<char> = text.chars().collect();
    let mut senses: Vec<Sense> = Vec::new();
    let mut current = Sense {
        group: None,
        category: None,
        number: None,
        text: String::new(),
    };
    let mut i = 0usize;
    let mut next_plain_num: Option<u32> = match digit_run(&chars, 0) {
        Some((1, _)) => Some(1),
        _ => None,
    };

    while i < chars.len() {
        if matches_at(&chars, i, FREQ_LABEL) {
            break;
        }
        let marker = match_sense_marker(&chars, i).map(|m| {
            let len = m.full.chars().count();
            (
                Sense {
                    group: m.group,
                    category: Some(m.category),
                    number: m.number,
                    text: String::new(),
                },
                len,
            )
        });
        // A plain enumeration ("1 ... 2 ...") has no category at all.
        let marker = marker.or_else(|| {
            let expected = next_plain_num?;
            let (n, end) = digit_run(&chars, i)?;
            (n == expected).then(|| {
                next_plain_num = Some(expected + 1);
                (
                    Sense {
                        group: None,
                        category: None,
                        number: Some(n.to_string()),
                        text: String::new(),
                    },
                    end - i,
                )
            })
        });
        if let Some((sense, len)) = marker {
            if !current.text.trim().is_empty() || current.category.is_some() {
                senses.push(current);
            }
            current = sense;
            i += len;
            continue;
        }
        current.text.push(chars[i]);
        i += 1;
    }
    if !current.text.trim().is_empty() || current.category.is_some() {
        senses.push(current);
    }
    senses
}

/// Renders the body the way the web edition of 英辞郎 lays an entry out: a
/// heading per group+part-of-speech ("1他動"), its senses numbered beneath
/// it, and each example sentence on its own line.
fn body_html(text: &str) -> String {
    let (_, heading_size, _) = sizes();
    let mut out = String::new();
    let mut heading = None;
    for sense in parse_senses(text) {
        let sense_heading = sense
            .category
            .as_ref()
            .map(|category| format!("{}{category}", sense.group.clone().unwrap_or_default()));
        if sense_heading.is_some() && sense_heading != heading {
            out.push_str(&format!(
                "<div style=\"color:{SENSE_GREEN};font-size:{heading_size}px;\
                 font-weight:600;margin-top:6px;\">{}</div>",
                escape(sense_heading.as_deref().unwrap_or_default())
            ));
            heading = sense_heading;
        }
        let (definition, examples) = split_examples(sense.text.trim());
        let number = match &sense.number {
            Some(n) => format!("<span style=\"color:{SENSE_GREEN};\">{n}.</span> "),
            None => String::new(),
        };
        // Indent with non-breaking spaces: NSAttributedString's HTML
        // importer drops CSS margins (a `margin-left` div comes back with
        // zero paragraph indent), but keeps &nbsp;.
        out.push_str(&format!(
            "<div>&nbsp;&nbsp;{number}{}</div>",
            inline(&definition, false)
        ));
        for example in examples {
            out.push_str(&format!(
                "<div>&nbsp;&nbsp;&nbsp;&nbsp;{}</div>",
                inline(&format!("・{example}"), true)
            ));
        }
    }
    out
}

/// Splits a sense into its definition and any example sentences. Only a
/// `・` that starts an example counts: the same character joins the parts
/// of katakana compounds ("ラグビー・ユニオン") and syllable breaks, so it
/// has to be followed by the Latin text an example opens with.
fn split_examples(text: &str) -> (String, Vec<String>) {
    let chars: Vec<char> = text.chars().collect();
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let starts_example = c == '・'
            && chars
                .get(i + 1)
                .is_some_and(|n| n.is_ascii_alphanumeric() || matches!(n, '"' | '\'' | '(' | '“'));
        if starts_example {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    parts.push(current);
    let mut parts = parts.into_iter().map(|p| p.trim().to_string());
    (
        parts.next().unwrap_or_default(),
        parts.filter(|p| !p.is_empty()).collect(),
    )
}

/// Escapes sense text and marks up what the web edition shows specially: a
/// leading field tag in 《》 ("コ" -> "《コ》"), 補 notes as ◆, and
/// cross-references stripped of their `<→ >` wrapper. The definition itself
/// is pink; everything explaining it - bracketed asides, the field tag, a
/// 補 note and anything after it, a `＝` cross-reference - is gray.
fn inline(text: &str, gray: bool) -> String {
    let text = strip_cross_reference_markup(text);
    let (tag, rest) = split_field_tag(&text);
    let mut out = String::new();
    if let Some(tag) = tag {
        out.push_str(&span(GRAY, &escape(&format!("《{tag}》"))));
    }
    out.push_str(&colorize(rest.trim_start(), gray));
    out
}

fn span(color: &str, inner: &str) -> String {
    format!("<span style=\"color:{color};\">{inner}</span>")
}

const OPENING: &[char] = &['〔', '［', '（', '〈', '《', '【', '「', '『', '(', '['];
const CLOSING: &[char] = &['〕', '］', '）', '〉', '》', '】', '」', '』', ')', ']'];

/// Colors a sense's text: pink for the definition, gray for anything
/// bracketed (of any bracket style), and gray from a 補 note (shown as ◆,
/// the way the web edition does) or a `＝` cross-reference to the end.
fn colorize(text: &str, force_gray: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut run = String::new();
    let mut run_gray = true;
    let mut depth = 0usize;
    let mut rest_gray = force_gray;
    let mut i = 0usize;

    let push = |run: &mut String, gray: bool, out: &mut String| {
        if !run.is_empty() {
            out.push_str(&span(if gray { GRAY } else { PINK }, &escape(run)));
            run.clear();
        }
    };

    while i < chars.len() {
        let c = chars[i];
        // "補 ..." is a note; the web edition marks it ◆.
        if c == '補' && matches!(chars.get(i + 1), Some('\u{a0}') | Some(' ')) {
            push(&mut run, run_gray, &mut out);
            rest_gray = true;
            run_gray = true;
            run.push('◆');
            i += 2;
            continue;
        }
        if c == '＝' {
            rest_gray = true;
        }
        if OPENING.contains(&c) {
            depth += 1;
        }
        let gray = rest_gray || depth > 0;
        if gray != run_gray {
            push(&mut run, run_gray, &mut out);
            run_gray = gray;
        }
        run.push(c);
        if CLOSING.contains(&c) {
            depth = depth.saturating_sub(1);
            // The closing bracket itself stays gray; what follows may not.
        }
        i += 1;
    }
    push(&mut run, run_gray, &mut out);
    out
}

/// A field tag - "コ" (computing), "海事", "金融", "言語学" - is a short
/// run of kanji/katakana before a space at the very start of a sense. It's
/// recognizable because Japanese text otherwise has no spaces, and the
/// kanji/katakana-only test keeps ordinary definitions (which start with a
/// bracket, kana, or Latin text) from matching.
fn split_field_tag(text: &str) -> (Option<String>, &str) {
    let Some((head, rest)) = text.split_once(['\u{a0}', ' ']) else {
        return (None, text);
    };
    // A tag always has the definition itself after it. When what follows is
    // a 補 note instead, the "tag" is really the whole definition
    // ("名 日本 補 略 JPN" defines Japan as 日本; 日本 is not a field).
    let is_tag = !head.is_empty()
        && head != "補"
        && head.chars().count() <= 4
        && head.chars().all(|c| {
            ('\u{4e00}'..='\u{9fff}').contains(&c) || ('\u{30a0}'..='\u{30ff}').contains(&c)
        })
        && !rest.trim_start().starts_with('補');
    if is_tag {
        (Some(head.to_string()), rest)
    } else {
        (None, text)
    }
}

/// Turns Eijiro's `<→word>` cross-reference wrapper into just the word, the
/// way the web edition shows it ("＝<→scend>" -> "＝scend").
fn strip_cross_reference_markup(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("<→") {
        out.push_str(&rest[..start]);
        let after = &rest[start + "<→".len()..];
        match after.find('>') {
            Some(end) => {
                out.push_str(&after[..end]);
                rest = &after[end + 1..];
            }
            None => {
                rest = after;
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// If `chars[pos..]` starts with a maximal run of ASCII digits not
/// immediately preceded by another digit (so e.g. the "554" in "2,554"
/// isn't mistaken for a lone number, since `,` isn't a digit - it's instead
/// rejected by value mismatch against the expected sense count), returns
/// the parsed number and the index just past it.
fn digit_run(chars: &[char], pos: usize) -> Option<(u32, usize)> {
    if pos > 0
        && chars
            .get(pos - 1)
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false)
    {
        return None;
    }
    if !chars.get(pos).map(|c| c.is_ascii_digit()).unwrap_or(false) {
        return None;
    }
    let mut end = pos;
    while chars.get(end).map(|c| c.is_ascii_digit()).unwrap_or(false) {
        end += 1;
    }
    chars[pos..end]
        .iter()
        .collect::<String>()
        .parse()
        .ok()
        .map(|n| (n, end))
}

/// A sense marker's text and its parts.
struct Marker {
    full: String,
    group: Option<String>,
    category: String,
    number: Option<String>,
}

/// Matches a sense marker at `pos`. The full shape, seen on a word with
/// multiple top-level meaning groups like "send" ("1-他動-1", "1-他動-2",
/// ..., "1-名", "2-名・動", ...), is an optional leading sense-*group*
/// number (`<digits>-`), then one of the 2-char or 1-char categories, then
/// either `-` and one or more ASCII digits for the sub-sense number
/// ("他動-1") or - when that category has only one sense within its group
/// and so isn't numbered - nothing further ("1-名", immediately followed by
/// a plain space before the definition text). A word with only one meaning
/// group omits the group prefix entirely and looks just like the
/// non-grouped form always did ("他動-1", "名 ...").
///
/// The whole marker is returned verbatim, group prefix and all, rather
/// than reformatted, so "1-他動-1" renders as 【1-他動-1】 - the exact
/// tag Dictionary.app's own structured view uses for this entry (visible
/// as "{1-他動-1}:" there), just swapping the braces for the app's own
/// bracket style.
///
/// The 1-char categories especially need *some* disambiguator: a bare "動"
/// on its own is indistinguishable from the same character occurring
/// naturally inside ordinary text (e.g. "動" inside "人事異動"). The group
/// prefix (an ASCII digit run immediately followed by `-` then a known
/// category) is unambiguous on its own - ordinary prose doesn't contain
/// that shape - and disambiguates every case that has one; for a bare,
/// group-less, unnumbered category, requiring a following space works
/// instead, since Eijiro's own category labels are always immediately
/// followed by a space before the definition text while ordinary Japanese
/// prose doesn't otherwise contain ASCII spaces at all - so "動" inside
/// "人事異動" is followed by more text/particles, never a space, and isn't
/// mistaken for a marker. Longer categories are checked first so e.g.
/// "自動-1" isn't mistaken for a bare "動-" partway through it.
fn match_sense_marker(chars: &[char], pos: usize) -> Option<Marker> {
    let mut cursor = pos;
    while chars
        .get(cursor)
        .map(|c| c.is_ascii_digit())
        .unwrap_or(false)
    {
        cursor += 1;
    }
    let has_group = cursor > pos && chars.get(cursor) == Some(&'-');
    let category_pos = if has_group { cursor + 1 } else { pos };
    let group = has_group.then(|| chars[pos..cursor].iter().collect::<String>());

    let category_at = |at: usize| {
        SENSE_MARKERS_2CHAR
            .iter()
            .find(|c| matches_at(chars, at, c))
            .or_else(|| {
                SENSE_MARKERS_1CHAR
                    .iter()
                    .find(|c| matches_at(chars, at, c))
            })
    };
    let first = category_at(category_pos)?;
    // A sense can carry two parts of speech joined by "・" ("2-名・動").
    let mut after = category_pos + first.chars().count();
    let mut category = (*first).to_string();
    while chars.get(after) == Some(&'・') {
        let Some(next) = category_at(after + 1) else {
            break;
        };
        category.push('・');
        category.push_str(next);
        after += 1 + next.chars().count();
    }
    let marker = |end: usize, number: Option<String>| Marker {
        full: chars[pos..end].iter().collect(),
        group: group.clone(),
        category: category.clone(),
        number,
    };

    if chars.get(after) == Some(&'-') {
        let digits_start = after + 1;
        let mut digits_end = digits_start;
        while chars
            .get(digits_end)
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false)
        {
            digits_end += 1;
        }
        if digits_end > digits_start {
            let number = chars[digits_start..digits_end].iter().collect();
            return Some(marker(digits_end, Some(number)));
        }
    }
    if has_group {
        return Some(marker(after, None));
    }
    // A bare category needs the space (U+00A0 in DCS's text, sometimes a
    // plain ASCII space) that separates a real marker from its definition.
    // A newline doesn't count (the "形" ending "eatの過去形\n" isn't a
    // marker), nor does a space leading into a 補 note or an example (the
    // "形" in "goの過去形 補 語源..."), since a definition never starts
    // with either.
    // Inside a 補 note the same characters are ordinary words, not a new
    // sense: "補 略 JPN" says the abbreviation is JPN, and its 略 is
    // followed by a space just like a real 略 marker would be.
    let after_note = pos >= 2
        && chars[pos - 1].is_whitespace()
        && (chars[pos - 2] == '補' || chars[pos - 2] == '◆');
    if !after_note
        && matches!(chars.get(after), Some('\u{a0}') | Some(' '))
        && !matches!(chars.get(after + 1), Some('補') | Some('・') | None)
    {
        return Some(marker(after, None));
    }
    None
}

/// Diagnostic for `--scan-markers` (see `main.rs`): finds `<1-2 Han
/// chars>-<digits>` runs that [`match_sense_marker`] does *not* already
/// recognize at that position - candidates for a part-of-speech category
/// this module hasn't been told about yet, the same shape of bug fixed
/// twice already ("定"/"不", then "連結"). This is a *development* tool,
/// not a fallback used in real formatting: tested against a broad word
/// sample, plenty of ordinary text also has this exact shape by
/// coincidence and isn't a marker at all - e.g. a melting point of
/// "-272.2℃" in a chemistry entry reads as "融点-27" (融点 = "melting
/// point"), a real word immediately followed by a negative number, not a
/// dictionary tag. Every candidate this turns up needs a human to look at
/// the surrounding text and decide.
pub fn scan_unknown_markers(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let is_han = |c: char| ('\u{4e00}'..='\u{9fff}').contains(&c);
    let is_known = |s: &str| SENSE_MARKERS_1CHAR.contains(&s) || SENSE_MARKERS_2CHAR.contains(&s);
    let mut found = Vec::new();
    // Anchor on "-<digit>", the strong, nearly-unique signal a numbered
    // marker always ends with, then look at the 1 or 2 Han characters
    // immediately before it - the only two lengths a real category can
    // be. Checking outward from the dash (rather than scanning forward
    // and greedily grabbing the longest Han run, which is what an
    // earlier version of this function did) avoids mistaking the last
    // character of the *previous* sense's ordinary text for part of the
    // marker: Eijiro concatenates senses with no separator at all, so a
    // real marker can be directly preceded by a kanji that has nothing
    // to do with it (e.g. "…宮殿" then "名-2" - the "殿" belongs to
    // "宮殿", not to the marker).
    for i in 0..chars.len() {
        if !(chars[i] == '-' && chars.get(i + 1).is_some_and(|c| c.is_ascii_digit())) {
            continue;
        }
        let one = (i >= 1 && is_han(chars[i - 1])).then(|| chars[i - 1..i].iter().collect::<String>());
        let two = (i >= 2 && is_han(chars[i - 2]) && is_han(chars[i - 1]))
            .then(|| chars[i - 2..i].iter().collect::<String>());
        if one.as_deref().is_some_and(is_known) || two.as_deref().is_some_and(is_known) {
            continue; // already explained by the whitelist
        }
        let Some(candidate) = two.or(one) else { continue };
        let marker_start = i - candidate.chars().count();
        let ctx_start = marker_start.saturating_sub(6);
        let ctx_end = (i + 3).min(chars.len());
        let before: String = chars[ctx_start..marker_start].iter().collect();
        let after: String = chars[i..ctx_end].iter().collect();
        found.push(format!("{before}【{candidate}】{after}"));
    }
    found
}

fn matches_at(chars: &[char], pos: usize, lit: &str) -> bool {
    lit.chars()
        .enumerate()
        .all(|(offset, c)| chars.get(pos + offset) == Some(&c))
}

fn escape(s: &str) -> String {
    s.chars().map(escape_char).collect()
}

fn escape_char(c: char) -> String {
    match c {
        '&' => "&amp;".to_string(),
        '<' => "&lt;".to_string(),
        '>' => "&gt;".to_string(),
        '\n' => "<br>".to_string(),
        _ => c.to_string(),
    }
}

/// Parses `DCSCopyDefinitionMarkup`'s structured (X)HTML and renders it to
/// the same badged HTML [`single_entry_html`] produces from plain text -
/// but reading real per-sense boundaries and part-of-speech tags from the
/// dictionary's own tags (`<div class="b1">`, `<span class="m4">`, ...)
/// instead of pattern-matching a closed whitelist of known category
/// strings against a flattened run-on string. A category this module has
/// never heard of ("連結", "映画", ...) just reads correctly, the same as
/// any other, because its tag is read directly rather than guessed at.
///
/// Class vocabulary (confirmed against the installed Eijiro/Reijiro/
/// Waeijiro dictionaries - see the knowledge-base note
/// `DictionaryServices経由の辞書検索` and the reference implementation at
/// `~/Github/parse_dictionaries/eijiro_markup_format.py`, which is where
/// this mapping comes from):
///
/// - `div.b2` - one meta-info line (level/pronunciation/inflections/...),
///   its fields each labeled by a `span.m3` immediately before the value.
/// - `div.b1` - one sense; `span.m4` inside it holds its tag ("名-1",
///   "1-他動-2", "連結", ...).
/// - `div.ex` - an example sentence, attached to the `div.b1` right before
///   it.
/// - `div.b3` - frequency-ranking stats; dropped, matching the plain-text
///   path's own `頻度` handling.
/// - `span.m1` - a plain inline field/domain label ("気象", "建築", ...) -
///   rendered in 《》, the same as the plain-text path's guessed field tag.
/// - `span.m2` - "補" introduces a supplementary note (rendered as "◆",
///   the same as the plain-text path); any other value is plain inline
///   text (e.g. "複" marking a variant form inside a 変化 field).
/// - `span.m3` - inside a `div.b1`/`div.ex`, an inline annotation label
///   ("同", "語源", "参考", "用法", ...), rendered as 【label】.
/// - a plain `<a>` (Eijiro's `<→word>` cross-reference) - its own text
///   just flows into the surrounding run; the literal "<→"/">" around it
///   survive as ordinary text from their text-node siblings, so
///   [`strip_cross_reference_markup`] still strips them exactly as it does
///   in the plain-text path.
/// For `--test-markup-parse`: exercises the markup parser/renderer
/// directly on an already-fetched markup string, without going through
/// `dcs::lookup_markup` at all - see that function's own doc comment for
/// why calling it is currently disabled.
pub fn render_markup(headword: &str, markup: &str) -> Option<String> {
    self::markup::render(headword, markup)
}

mod markup {
    use super::*;

    /// One resolved sense: its raw tag text (for grouping/numbering) and
    /// already-styled HTML for its own definition and each example.
    struct Sense {
        tag: Option<String>,
        html: String,
        examples: Vec<String>,
    }

    /// All the markup content for one `d:title` - a query can resolve to a
    /// document group spanning more than one distinct headword (see
    /// [`render`]'s own doc comment), and each gets its own `Group`.
    struct Group {
        title: Option<String>,
        fields: Vec<(String, String)>,
        senses: Vec<Sense>,
    }

    /// Renders one entry's markup, or `None` if it didn't parse into
    /// anything usable (caller falls back to the plain-text heuristic
    /// parse - see [`to_badged_html`]). Used by `--test-markup-parse`
    /// (`render_markup`), which wants one combined preview rather than
    /// [`render_groups`]'s per-title breakdown.
    pub fn render(headword: &str, markup: &str) -> Option<String> {
        let groups = build_groups(markup);
        if groups.is_empty() {
            return None;
        }
        let blocks: Vec<String> = groups.iter().map(|g| render_group(headword, g)).collect();
        Some(blocks.join("<hr style=\"border:none;border-top:1px solid @@pda:rule@@;margin:10px 0;\">"))
    }

    /// Same parse as [`render`], but returns each `d:title` group
    /// separately as `(dedup key, html)` instead of joining them into one
    /// block. [`to_badged_html`] needs this granularity: two *different*
    /// top-level queries (e.g. "willed" and, separately, the "will" its
    /// own unconditional inflection guess also tries) can each pull in a
    /// document group that includes the same "will" verb entry, but paired
    /// with different sibling documents each time (one alongside the
    /// "willed" adjective, the other alongside the "Will" proper-noun
    /// entry) - so the two fetches' raw markup strings never match closely
    /// enough for a whole-string dedup to catch it, even though the
    /// "will"-titled *content* is byte-for-byte identical both times and
    /// showing it twice would be a plainly redundant duplicate card. The
    /// key is a sorted-character signature of the rendered group (title +
    /// fields + senses), same rationale as `dcs::lookup_all`'s own
    /// dedup - order-independent so it also still catches the coarser
    /// court/Court-style reordering within a single group.
    pub fn render_groups(headword: &str, markup: &str) -> Option<Vec<(String, String)>> {
        let groups = build_groups(markup);
        if groups.is_empty() {
            return None;
        }
        Some(
            groups
                .iter()
                .map(|g| {
                    let html = render_group(headword, g);
                    let mut key: Vec<char> = html.chars().collect();
                    key.sort_unstable();
                    (key.into_iter().collect::<String>(), html)
                })
                .collect(),
        )
    }

    /// Parses `markup` into its per-`d:title` [`Group`]s - see
    /// [`render_groups`]'s doc comment for why a query's documents are
    /// grouped by title rather than always flattened into one.
    fn build_groups(markup: &str) -> Vec<Group> {
        let mut groups: Vec<Group> = Vec::new();
        for doc in split_documents(markup) {
            // The markup carries a DOCTYPE (XHTML 1.1); roxmltree refuses
            // any DTD by default (entity-expansion hardening), so it has
            // to be allowed explicitly here.
            let options = roxmltree::ParsingOptions {
                allow_dtd: true,
                ..Default::default()
            };
            let Ok(tree) = roxmltree::Document::parse_with_options(doc, options) else {
                continue;
            };
            let Some(entry) = tree.descendants().find(|n| n.has_tag_name("entry")) else {
                continue;
            };
            // The dictionary's own canonical headword for *this* document,
            // read from its `d:title` - not necessarily what was queried
            // with: DCS's own inflection/case matching can resolve a query
            // like "clicked" to the base entry "click" (`d:title="click"`).
            // A single query can also resolve to a *group* of documents
            // that don't all share a headword at all - e.g. "willed" pulls
            // in both the adjective entry "willed" itself and the verb
            // entry "will" it's an inflection of, each its own document
            // with its own title - so documents are grouped by title
            // (consecutive documents sharing one reuse the same group,
            // mirroring how a single word's own noun/verb senses, like
            // "house", already come back as same-titled documents) rather
            // than all flattened under whichever title happened to come
            // first, which used to show "will"'s entire verb definition
            // mixed into a card headed "willed".
            let title = entry
                .attributes()
                .find(|a| a.name() == "title")
                .map(|a| a.value().to_string());
            if !matches!(groups.last(), Some(g) if g.title == title) {
                groups.push(Group {
                    title: title.clone(),
                    fields: Vec::new(),
                    senses: Vec::new(),
                });
            }
            let group = groups.last_mut().unwrap();
            for div in entry
                .children()
                .filter(|n| n.is_element() && n.tag_name().name() == "div")
            {
                match div.attribute("class").unwrap_or("") {
                    "b2" => group.fields.extend(meta_fields(div)),
                    "b1" => {
                        let (tag, html) = render_div(div, false);
                        group.senses.push(Sense {
                            tag,
                            html,
                            examples: Vec::new(),
                        });
                    }
                    "ex" => {
                        let (_, html) = render_div(div, true);
                        if let Some(last) = group.senses.last_mut() {
                            last.examples.push(html);
                        }
                    }
                    // "b3" (frequency stats) and anything else: dropped,
                    // matching the plain-text path's own 頻度 handling.
                    _ => {}
                }
            }
        }
        groups.retain(|g| !g.senses.is_empty());
        groups
    }

    /// Renders one title group's own headword line, inflection line, and
    /// senses - the body [`render`] used to build once per whole markup
    /// string, now built once per [`Group`].
    fn render_group(headword: &str, group: &Group) -> String {
        let field = |label: &str| -> Option<String> {
            group
                .fields
                .iter()
                .find(|(l, _)| l == label)
                .map(|(_, v)| {
                    v.trim_matches(|c: char| c == '、' || c == '！' || c.is_whitespace())
                        .to_string()
                })
                .filter(|v| !v.is_empty())
        };
        let (_body_size, medium_size, head_size) = sizes();
        let mut line1_parts = vec![format!(
            "<span style=\"font-size:{head_size}px;font-weight:600;color:{PINK};\">{}</span>",
            escape(group.title.as_deref().unwrap_or(headword))
        )];
        for label in ["発音", "分節"] {
            if let Some(v) = field(label) {
                line1_parts.push(format!(
                    "<span style=\"font-size:{medium_size}px;color:{GRAY};\">{}</span>",
                    escape(&v)
                ));
            }
        }
        let line1 = format!(
            "<div>{}</div>",
            line1_parts.join(&format!(" <span style=\"color:{GRAY};\">|</span> "))
        );
        let line2 = field("変化").map(|v| {
            format!(
                "<div style=\"font-size:{medium_size}px;color:{GRAY};margin-top:2px;\">{}</div>",
                escape(&v)
            )
        });

        let mut html = line1;
        if let Some(l2) = line2 {
            html.push_str(&l2);
        }
        html.push_str(&format!(
            "<div style=\"margin-top:8px;\">{}</div>",
            render_senses(&group.senses)
        ));
        html
    }

    /// Splits a possibly-multi-document markup string - an entry with very
    /// distinct homographs ("house" the noun vs. the verb) comes back as
    /// more than one `<?xml version...?>` document concatenated - into its
    /// individual documents.
    fn split_documents(markup: &str) -> Vec<&str> {
        let starts: Vec<usize> = markup.match_indices("<?xml version").map(|(i, _)| i).collect();
        if starts.is_empty() {
            return vec![markup];
        }
        starts
            .iter()
            .enumerate()
            .map(|(i, &start)| {
                let end = starts.get(i + 1).copied().unwrap_or(markup.len());
                &markup[start..end]
            })
            .collect()
    }

    /// Reads a `div.b2` meta-info line into `(label, value)` pairs, one per
    /// `span.m3` inside it and the plain text running up to the next one -
    /// replacing the old fixed-order `HEADER_LABELS` scan: whatever labels
    /// this particular entry actually has are read directly, in whatever
    /// order they actually appear.
    fn meta_fields(div: roxmltree::Node) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut label: Option<String> = None;
        let mut value = String::new();
        let flush = |label: &mut Option<String>, value: &mut String, out: &mut Vec<(String, String)>| {
            if let Some(l) = label.take() {
                out.push((l, std::mem::take(value)));
            } else {
                value.clear();
            }
        };
        for node in div.descendants().filter(|n| n.is_text() || is_m3(n)) {
            if is_m3(&node) {
                flush(&mut label, &mut value, &mut out);
                label = Some(all_text(node));
            } else {
                value.push_str(node.text().unwrap_or(""));
            }
        }
        flush(&mut label, &mut value, &mut out);
        out
    }

    fn is_m3(node: &roxmltree::Node) -> bool {
        node.is_element() && node.attribute("class") == Some("m3")
    }

    /// Renders one `div.b1`/`div.ex` node: walks its children in document
    /// order, pulling out the tag (`span.m4`, not rendered inline) and the
    /// inline annotations (`span.m1`/`span.m2`/`span.m3`), and running
    /// everything else - plain text and any other element's own text
    /// (chiefly a `<a>` cross-reference) - through the same
    /// [`strip_cross_reference_markup`] + [`colorize`] pass the plain-text
    /// path uses for bracket-graying and `＝`/`補` handling. `force_gray`
    /// renders the whole thing gray, for an example sentence.
    fn render_div(div: roxmltree::Node, force_gray: bool) -> (Option<String>, String) {
        let mut tag = None;
        let mut html = String::new();
        let mut run = String::new();
        // "補" (◆) introduces a supplementary note that runs to the end of
        // the sense - once seen, everything after it in this div is gray
        // even outside of brackets, the same as the plain-text path's
        // `colorize` does for its own "補 " detection (`rest_gray`).
        let mut after_note = false;
        let flush = |run: &mut String, html: &mut String, after_note: bool| {
            // Trim only at the very start of the div's rendered text (the
            // space that always separates a `span.m4` tag from what
            // follows it, e.g. "副-1<space>かえって..." - not meaningful
            // content) - a boundary in the *middle*, like the space
            // before/after an m1/m2/m3 span, is real inter-word spacing
            // and stays as-is.
            let text = if html.is_empty() { run.trim_start() } else { run.as_str() };
            if !text.is_empty() {
                let text = strip_cross_reference_markup(text);
                html.push_str(&colorize(&text, force_gray || after_note));
            }
            run.clear();
        };
        for child in div.children() {
            if child.is_text() {
                run.push_str(child.text().unwrap_or(""));
                continue;
            }
            if !child.is_element() {
                continue;
            }
            match child.attribute("class").unwrap_or("") {
                "m4" => tag = Some(all_text(child)),
                "m1" => {
                    flush(&mut run, &mut html, after_note);
                    html.push_str(&span(GRAY, &escape(&format!("《{}》", all_text(child)))));
                }
                "m3" => {
                    flush(&mut run, &mut html, after_note);
                    html.push_str(&span(GRAY, &escape(&format!("【{}】", all_text(child)))));
                }
                "m2" => {
                    let text = all_text(child);
                    if text == "補" {
                        flush(&mut run, &mut html, after_note);
                        html.push_str(&span(GRAY, "◆"));
                        after_note = true;
                    } else {
                        run.push_str(&text);
                    }
                }
                // Anything else (chiefly a bare `<a>` cross-reference):
                // its own text joins the surrounding run as ordinary text.
                _ => run.push_str(&all_text(child)),
            }
        }
        let trimmed = run.trim_end();
        run.truncate(trimmed.len());
        flush(&mut run, &mut html, after_note);
        (tag, html)
    }

    /// All of a node's descendant text, concatenated in document order.
    fn all_text(node: roxmltree::Node) -> String {
        node.descendants()
            .filter(|n| n.is_text())
            .filter_map(|n| n.text())
            .collect()
    }

    /// A sense's tag split into its heading key (everything but the
    /// trailing `-<digits>`, with any internal `-` dropped so a
    /// group-prefixed tag like "1-他動-2" reads as the same "1他動"
    /// heading the plain-text path already shows) and its number.
    fn split_tag(tag: &str) -> (String, Option<String>) {
        if let Some(dash) = tag.rfind('-') {
            let (head, num) = (&tag[..dash], &tag[dash + 1..]);
            if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
                return (head.replace('-', ""), Some(num.to_string()));
            }
        }
        (tag.replace('-', ""), None)
    }

    /// Lays out the resolved senses exactly like the plain-text path's own
    /// `body_html`: a heading per distinct part-of-speech, its senses
    /// numbered beneath it, each example on its own indented line.
    fn render_senses(senses: &[Sense]) -> String {
        let (_, heading_size, _) = sizes();
        let mut out = String::new();
        let mut heading: Option<String> = None;
        for sense in senses {
            let (heading_key, number) = match &sense.tag {
                Some(tag) => {
                    let (key, number) = split_tag(tag);
                    (Some(key), number)
                }
                None => (None, None),
            };
            if heading_key.is_some() && heading_key != heading {
                out.push_str(&format!(
                    "<div style=\"color:{SENSE_GREEN};font-size:{heading_size}px;\
                     font-weight:600;margin-top:6px;\">{}</div>",
                    escape(heading_key.as_deref().unwrap_or_default())
                ));
                heading = heading_key;
            }
            let number_html = match &number {
                Some(n) => format!("<span style=\"color:{SENSE_GREEN};\">{n}.</span> "),
                None => String::new(),
            };
            out.push_str(&format!("<div>&nbsp;&nbsp;{number_html}{}</div>", sense.html));
            for example in &sense.examples {
                out.push_str(&format!("<div>&nbsp;&nbsp;&nbsp;&nbsp;{example}</div>"));
            }
        }
        out
    }
}
