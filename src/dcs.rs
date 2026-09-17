//! Minimal bindings to the private DictionaryServices.framework (DCS*),
//! the same API Dictionary.app itself uses. There is no public SDK header
//! for this framework, so the symbols are resolved at runtime with dlopen/
//! dlsym (mirroring the working reference implementation in
//! `~/Github/parse_dictionaries/dict_services_lookup.py`) rather than
//! linked against at build time.

use std::ffi::{c_void, CString};
use std::ptr::NonNull;
use std::sync::OnceLock;

use objc2_core_foundation::{CFIndex, CFRange, CFRetained, CFSet, CFString};

const DCS_FRAMEWORK_PATH: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/DictionaryServices.framework/DictionaryServices";

type CFTypeRefRaw = *const c_void;

struct DcsFns {
    copy_available_dictionaries: unsafe extern "C" fn() -> CFTypeRefRaw,
    dictionary_get_short_name: unsafe extern "C" fn(CFTypeRefRaw) -> CFTypeRefRaw,
    get_term_range_in_string: unsafe extern "C" fn(CFTypeRefRaw, CFTypeRefRaw, CFIndex) -> CFRange,
    copy_text_definition:
        unsafe extern "C" fn(CFTypeRefRaw, CFTypeRefRaw, CFIndex, CFIndex) -> CFTypeRefRaw,
}

// DCSCopyDefinitionMarkup is intentionally not resolved/called here - see
// lookup_markup's doc comment for the (extensively investigated, still
// unexplained) crash that ruled it out.

static DCS_FNS: OnceLock<DcsFns> = OnceLock::new();

fn dcs() -> &'static DcsFns {
    DCS_FNS.get_or_init(|| unsafe {
        let path = CString::new(DCS_FRAMEWORK_PATH).unwrap();
        let handle = libc::dlopen(path.as_ptr(), libc::RTLD_NOW);
        if handle.is_null() {
            panic!("mouse-dict-ocr: failed to dlopen DictionaryServices.framework");
        }
        let sym = |name: &str| -> *mut c_void {
            let cname = CString::new(name).unwrap();
            let p = libc::dlsym(handle, cname.as_ptr());
            if p.is_null() {
                panic!("mouse-dict-ocr: DictionaryServices.framework is missing symbol {name}");
            }
            p
        };
        DcsFns {
            copy_available_dictionaries: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn() -> CFTypeRefRaw,
            >(sym("DCSCopyAvailableDictionaries")),
            dictionary_get_short_name: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(CFTypeRefRaw) -> CFTypeRefRaw,
            >(sym("DCSDictionaryGetShortName")),
            get_term_range_in_string: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(CFTypeRefRaw, CFTypeRefRaw, CFIndex) -> CFRange,
            >(sym("DCSGetTermRangeInString")),
            copy_text_definition: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(CFTypeRefRaw, CFTypeRefRaw, CFIndex, CFIndex) -> CFTypeRefRaw,
            >(sym("DCSCopyTextDefinition")),
        }
    })
}

/// One dictionary active in System Settings > Keyboard > Dictionary
/// (or ~/Library/Dictionaries). `dict_ref` stays valid for as long as the
/// owning [`DictionaryServices`] is alive.
pub struct DictEntry {
    pub short_name: String,
    dict_ref: CFTypeRefRaw,
}

/// Owns the live set of DCSDictionaryRefs returned by the framework so the
/// individual `dict_ref` pointers inside [`DictEntry`] stay valid.
pub struct DictionaryServices {
    _set: CFRetained<CFSet>,
    pub dictionaries: Vec<DictEntry>,
}

impl DictionaryServices {
    pub fn load() -> Self {
        unsafe {
            let raw = (dcs().copy_available_dictionaries)();
            let set_ptr = NonNull::new(raw as *mut CFSet)
                .expect("DCSCopyAvailableDictionaries returned NULL - no dictionaries installed");
            let set: CFRetained<CFSet> = CFRetained::from_raw(set_ptr);

            let count = set.count() as usize;
            let mut buf: Vec<*const c_void> = vec![std::ptr::null(); count];
            set.values(buf.as_mut_ptr());

            let mut dictionaries = Vec::with_capacity(count);
            for dict_ref in buf {
                let name_raw = (dcs().dictionary_get_short_name)(dict_ref);
                if name_raw.is_null() {
                    continue;
                }
                // DCSDictionaryGetShortName is a "Get" accessor: the caller
                // does not own the returned CFStringRef. Retain it so we can
                // safely read it through the typed wrapper.
                let name_ptr = NonNull::new(name_raw as *mut CFString).unwrap();
                let name_cf: CFRetained<CFString> = CFRetained::retain(name_ptr);
                dictionaries.push(DictEntry {
                    short_name: name_cf.to_string(),
                    dict_ref,
                });
            }

            Self {
                _set: set,
                dictionaries,
            }
        }
    }

    pub fn find(&self, short_name: &str) -> Option<&DictEntry> {
        self.dictionaries
            .iter()
            .find(|d| d.short_name == short_name)
    }
}

fn term_range(dict_ref: CFTypeRefRaw, word_ptr: CFTypeRefRaw, fallback_len: usize) -> (CFIndex, CFIndex) {
    let r = unsafe { (dcs().get_term_range_in_string)(dict_ref, word_ptr, 0) };
    if r.length <= 0 || r.location < 0 {
        (0, fallback_len as CFIndex)
    } else {
        (r.location, r.length)
    }
}

/// Tries a single literal string against the dictionary. Returns the
/// substring `DCSGetTermRangeInString` actually resolved (its own
/// longest-prefix trie match, which may be shorter than `candidate`) and
/// its definition text.
fn try_candidate(dict: &DictEntry, candidate: &str) -> Option<(String, String)> {
    let cf = CFString::from_str(candidate);
    let word_ptr = CFRetained::as_ptr(&cf).as_ptr() as CFTypeRefRaw;

    let (start, length) = term_range(dict.dict_ref, word_ptr, candidate.encode_utf16().count());
    if length <= 0 {
        return None;
    }

    let result_raw = unsafe { (dcs().copy_text_definition)(dict.dict_ref, word_ptr, start, length) };
    if result_raw.is_null() {
        return None;
    }
    let result_ptr = NonNull::new(result_raw as *mut CFString).unwrap();
    let result_cf: CFRetained<CFString> = unsafe { CFRetained::from_raw(result_ptr) };
    let text = result_cf.to_string();
    if text.is_empty() {
        return None;
    }

    let utf16: Vec<u16> = candidate.encode_utf16().collect();
    let start = start as usize;
    let end = (start + length as usize).min(utf16.len());
    let headword = String::from_utf16_lossy(&utf16[start.min(end)..end]);
    Some((headword, text))
}

/// Structured (X)HTML for `headword` via `DCSCopyDefinitionMarkup` - the
/// same call Dictionary.app itself uses to render its own entry view.
/// `headword` should be an exact term this dictionary already resolved
/// (in practice, the `headword` [`lookup_all`] found), so
/// `DCSGetTermRangeInString`'s trie match is unambiguous rather than
/// shortening it the way a raw OCR phrase might.
///
/// Calling the real `DCSCopyDefinitionMarkup` directly from this process
/// segfaults reliably - reproduced from this project's full binary and
/// from a from-scratch minimal Rust program with no dependency but `libc`
/// (no objc2, no CoreFoundation wrapper crate, no other framework linked),
/// using the same dlsym'd function pointer and arguments a C program using
/// the identical calling convention does *not* crash on, nor does the
/// reference Python implementation at
/// `~/Github/parse_dictionaries/dict_services_lookup.py`. So this instead
/// shells out to `packaging/dcs_markup_helper.c`'s compiled output - that
/// same working C logic, run as its own process - which sidesteps
/// whatever the Rust-specific interaction is. A `None` result (helper
/// binary missing, dictionary/word not found, or the odd crash the helper
/// itself still occasionally needs its own documented workaround for)
/// just means the caller falls back to the plain-text heuristic path.
pub fn lookup_markup(dict: &DictEntry, headword: &str) -> Option<String> {
    let helper = markup_helper_path()?;
    let output = std::process::Command::new(helper)
        .arg(&dict.short_name)
        .arg(headword)
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// Where the compiled `dcs_markup_helper.c` lives. Prefers the copy
/// `packaging/build_app.sh` places next to the app's own executable
/// (`Contents/MacOS/`) - the right one for the installed, portable .app
/// bundle - and falls back to the copy `build.rs` compiles into `OUT_DIR`
/// for a plain `cargo build`/`cargo run` without packaging.
fn markup_helper_path() -> Option<std::path::PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("dcs-markup-helper");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let baked = std::path::PathBuf::from(env!("DCS_MARKUP_HELPER_PATH"));
    baked.is_file().then_some(baked)
}

/// Common English inflections DCS's own trie matching doesn't always
/// destem on its own (varies by dictionary - e.g. a converted/imported
/// dictionary may lack the inflection index Apple's own dictionaries
/// have), so a plain plural like "catalysts" can fail to resolve even
/// though "catalyst" is a perfectly good headword. Cheap heuristic
/// fallbacks for the most common cases; not a real stemmer.
fn inflection_variants(word: &str) -> Vec<String> {
    let mut v = Vec::new();
    if let Some(stem) = word.strip_suffix("ies") {
        v.push(format!("{stem}y"));
    }
    if let Some(stem) = word.strip_suffix("ied") {
        v.push(format!("{stem}y"));
    }
    if let Some(stem) = word.strip_suffix("es") {
        v.push(stem.to_string());
    }
    if let Some(stem) = word.strip_suffix('s') {
        if !word.ends_with("ss") {
            v.push(stem.to_string());
        }
    }
    if let Some(stem) = word.strip_suffix("ing") {
        v.push(stem.to_string());
        v.push(format!("{stem}e"));
    }
    if let Some(stem) = word.strip_suffix("ed") {
        v.push(stem.to_string());
        v.push(format!("{stem}e"));
    }
    v.extend(spelling_variants(word));
    v
}

/// British <-> American spelling swaps ("honour"/"honor", "colour"/"color",
/// "realise"/"realize", "centre"/"center", ...), tried in both directions
/// since either spelling can show up on screen regardless of which one the
/// dictionary happens to use as its headword.
fn spelling_variants(word: &str) -> Vec<String> {
    let mut v = Vec::new();
    if let Some(stem) = word.strip_suffix("our") {
        v.push(format!("{stem}or"));
    }
    if let Some(stem) = word.strip_suffix("or") {
        v.push(format!("{stem}our"));
    }
    if let Some(stem) = word.strip_suffix("ise") {
        v.push(format!("{stem}ize"));
    }
    if let Some(stem) = word.strip_suffix("ize") {
        v.push(format!("{stem}ise"));
    }
    if let Some(stem) = word.strip_suffix("yse") {
        v.push(format!("{stem}yze"));
    }
    if let Some(stem) = word.strip_suffix("yze") {
        v.push(format!("{stem}yse"));
    }
    if let Some(stem) = word.strip_suffix("re") {
        if stem.chars().last().map(|c| !c.is_ascii_vowel_like()).unwrap_or(false) {
            v.push(format!("{stem}er"));
        }
    }
    if let Some(stem) = word.strip_suffix("er") {
        v.push(format!("{stem}re"));
    }
    v
}

trait AsciiVowelLike {
    fn is_ascii_vowel_like(&self) -> bool;
}
impl AsciiVowelLike for char {
    fn is_ascii_vowel_like(&self) -> bool {
        matches!(self.to_ascii_lowercase(), 'a' | 'e' | 'i' | 'o' | 'u')
    }
}

/// The opposite-case form of the whole candidate string (only its first
/// letter is toggled), so a hover on a capitalized proper noun like "Japan"
/// (the country) also surfaces a distinct lowercase common-noun entry like
/// "japan" (a lacquer finish) when one exists, and vice versa.
fn case_variant(s: &str) -> Option<String> {
    let mut chars = s.chars();
    let first = chars.next()?;
    if first.is_uppercase() {
        Some(first.to_lowercase().collect::<String>() + chars.as_str())
    } else if first.is_lowercase() {
        Some(first.to_uppercase().collect::<String>() + chars.as_str())
    } else {
        None
    }
}

/// Whether `definition` is nothing but a bare person-/place-name stub -
/// just the echoed headword line followed immediately by "人名" or "地名"
/// (e.g. "Wille\n人名 ウィレ"), with no レベル/発音/... header and no other
/// sense. Used to filter out the unconditional inflection guess below
/// landing on an unrelated proper name that happens to share a guessed
/// stem's spelling.
fn is_bare_name_stub(definition: &str) -> bool {
    let body = definition
        .split_once('\n')
        .map_or(definition, |(_, rest)| rest);
    let body = body.trim_start();
    body.starts_with("人名") || body.starts_with("地名")
}

const FREQ_LABEL: &str = "頻度";

/// What follows "<word>の" when Eijiro notes that an entry is an inflected
/// form of another word: "eatの過去形", "goの過去分詞形",
/// "teachの過去・過去分詞形", "mouseの複数形", "good、wellの比較級".
const INFLECTION_NOTES: &[&str] = &["過去", "複数形", "比較級", "最上級", "現在分詞", "三人称単数"];

/// Base forms an entry names itself an irregular inflection of - "ate"
/// ("eatの過去形") -> ["eat"], "better" ("good、wellの比較級") -> ["good",
/// "well"] - so they can be looked up too. Irregular forms can't be
/// derived by suffix stripping, but the dictionary already says what they
/// inflect from.
fn base_form_targets(definition: &str) -> Vec<String> {
    let text = match definition.find(FREQ_LABEL) {
        Some(idx) => &definition[..idx],
        None => definition,
    };
    let chars: Vec<char> = text.chars().collect();
    let mut targets: Vec<String> = Vec::new();
    for i in 0..chars.len() {
        if chars[i] != 'の' {
            continue;
        }
        let rest: String = chars[i + 1..].iter().take(6).collect();
        if !INFLECTION_NOTES.iter().any(|n| rest.starts_with(n)) {
            continue;
        }
        // Walk back over "word" or "word、word" immediately before "の".
        let mut end = i;
        loop {
            let mut start = end;
            while start > 0 && chars[start - 1].is_ascii_alphabetic() {
                start -= 1;
            }
            if start == end {
                break;
            }
            let word: String = chars[start..end].iter().collect();
            if !targets.contains(&word) {
                targets.push(word);
            }
            if start > 0 && chars[start - 1] == '、' {
                end = start - 1;
            } else {
                break;
            }
        }
    }
    targets
}

/// Detects a "see also" stub entry - some dictionaries give a spelling
/// variant no content of its own, just a pointer like
/// "名 〈英〉＝<→honor>" ("noun sense: British, see -> honor") - and
/// extracts the target word so it can be looked up too. Deliberately
/// narrow: only fires when the content besides the header line and 頻度
/// stats is short and contains a "->" arrow, so a `→` used as a mere aside
/// deep inside an otherwise full multi-sense entry (e.g. "lateral"'s
/// "＝<→lateral pass>" one sense out of a dozen) doesn't trigger an
/// unrelated extra lookup.
fn cross_reference_target(definition: &str, headword: &str) -> Option<String> {
    let body = definition
        .strip_prefix(headword)
        .and_then(|rest| rest.strip_prefix('\n'))
        .unwrap_or(definition);
    let after_header = match body.find('\n') {
        Some(idx) => &body[idx + 1..],
        None => body,
    };
    let before_freq = match after_header.find(FREQ_LABEL) {
        Some(idx) => &after_header[..idx],
        None => after_header,
    };
    let trimmed = before_freq.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 30 {
        return None;
    }
    let arrow_pos = trimmed.find('→')?;
    let rest = &trimmed[arrow_pos + '→'.len_utf8()..];
    let word: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphabetic() || *c == ' ' || *c == '-')
        .collect();
    let word = word.trim().to_string();
    if word.is_empty() {
        None
    } else {
        Some(word)
    }
}

/// Cap on distinct entries [`lookup_all`] collects, so an unlucky phrase
/// doesn't balloon the popup with dozens of shrunk candidates.
const MAX_RESULTS: usize = 6;

/// Looks up `phrase` in `dict`, matching Mouse Dictionary's own behavior:
/// try the whole (whitespace-delimited) phrase first, then progressively
/// drop the trailing word, collecting *every* distinct entry that resolves
/// along the way (by headword) rather than stopping at the first hit -
/// Mouse Dictionary itself shows all of "increased" / "increase" /
/// "increased cost" / "increase of" stacked when they're all valid entries
/// for a hovered phrase, not just the longest match.
///
/// `DCSGetTermRangeInString` already does its own longest-prefix trie match
/// at index 0 of whatever string it's given, so a phrase like
/// "in spite of him" first resolves to the dictionary's own idea of the
/// longest valid term starting there; if that specific term has no entry we
/// shrink word-by-word from the right, mirroring Mouse Dictionary's
/// candidate order ("in spite of" -> "in spite" -> "in"). At each length we
/// also try a few [`inflection_variants`] of the *first* word (so "warned
/// of" still finds a "warn of" phrasal-verb entry) and of the *last* word
/// (so a trailing plural/verb form like "catalysts" still finds
/// "catalyst"), since inflected forms don't always resolve on their own.
/// `(headword, plain-text definition, structured markup if available)` for
/// one resolved entry. The plain text still drives this module's own
/// candidate search (cross-reference and base-form detection read it), but
/// rendering should prefer the markup - see `format::to_badged_html`.
pub type Entry = (String, String, Option<String>);

pub fn lookup_all(dict: &DictEntry, phrase: &str) -> Vec<Entry> {
    // Every extra word is another round of DCS calls on the way down, and
    // idiom headwords don't run anywhere near a full line's length.
    const MAX_PHRASE_WORDS: usize = 8;
    let words: Vec<&str> = phrase.split_whitespace().take(MAX_PHRASE_WORDS).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut results: Vec<Entry> = Vec::new();
    // Dedup by the *definition text*, not the headword string - but by a
    // sorted-character signature of it, not the exact string: DCS matches
    // case-insensitively, so querying "Tried" resolves to the exact same
    // dictionary entry as "tried", but a headword with several homographs
    // (e.g. "court" the common noun/verb vs "Court" the surname) comes
    // back as those homographs' *plain text simply concatenated in a
    // different order* depending on the query's own case - same content,
    // same length, different arrangement - so an exact-string dedup key
    // doesn't catch it and both "court" and "Court" would otherwise show
    // up stacked with identical content. A permutation of the same text
    // sorts to the same key; two genuinely distinct entries that happen to
    // share a lowercase form (the country "Japan" vs. the lacquer finish
    // "japan") have different content, not just a different arrangement of
    // the same content, so they still sort to different keys and both get
    // shown, which is the point of trying the case swap at all.
    let mut seen_definitions = std::collections::HashSet::new();
    let mut push_result = |results: &mut Vec<Entry>, hw: String, def: String| -> bool {
        // Fetched *before* the dedup check, and used as the key when
        // present: DCSCopyDefinitionMarkup and DCSCopyTextDefinition don't
        // agree on how much a case-variant query narrows a multi-homograph
        // headword down to - querying "Court" (the case swap tried for
        // "court") gets back only the short proper-noun stub from
        // DCSCopyTextDefinition, but the *full* combined markup (all
        // homographs, "court" the common noun/verb included) from
        // DCSCopyDefinitionMarkup regardless - so comparing the plain text
        // alone would miss the duplicate this produces.
        let markup = lookup_markup(dict, &hw);
        let mut key: Vec<char> = markup.as_deref().unwrap_or(&def).chars().collect();
        key.sort_unstable();
        if seen_definitions.insert(key) {
            results.push((hw, def, markup));
            true
        } else {
            false
        }
    };

    'outer: for n in (1..=words.len()).rev() {
        let base = &words[..n];

        // Exact form first. Inflection variants are only speculative
        // guesses at what the *same* word "really" is, so only fall back
        // to them - and only take the first one that resolves, not every
        // one - when the exact form has no entry; trying every heuristic
        // suffix variant unconditionally surfaces unrelated noise (e.g.
        // "warned" -> the "-ed"+"e" guess "warne" hitting an unrelated
        // proper name entry even though the plain "-ed" strip "warn"
        // already resolved correctly).
        let mut hit = try_candidate(dict, &base.join(" "));
        // DCSGetTermRangeInString does its own longest-prefix match from
        // index 0, so for a multi-word candidate it can "succeed" by
        // matching only the first word and ignoring the rest entirely
        // (e.g. "tried to" resolves to just the adjective entry "tried",
        // silently dropping " to") - that's not a real phrase match, just
        // the single first word again (which n==1 will find on its own
        // regardless), so discard it here and keep trying the inflection
        // variants below, which can still surface a genuine phrase entry
        // like "try to".
        if n > 1 {
            if let Some((headword, _)) = &hit {
                if headword.chars().count() <= base[0].chars().count() {
                    hit = None;
                }
            }
        }
        if hit.is_none() {
            if let Some((first, rest)) = base.split_first() {
                hit = inflection_variants(first).into_iter().find_map(|variant| {
                    let candidate = std::iter::once(variant.as_str())
                        .chain(rest.iter().copied())
                        .collect::<Vec<_>>()
                        .join(" ");
                    // Same longest-prefix trap as above, now for a guessed
                    // stem: "hosing down" -> the "-ing" strip "hos down"
                    // resolves to the abbreviation entry "hos" on the first
                    // word alone, which would stop the search before the
                    // "-ing"+"e" guess "hose down" got its turn.
                    try_candidate(dict, &candidate)
                        .filter(|(headword, _)| n == 1 || headword.chars().count() > variant.chars().count())
                });
            }
        }
        if hit.is_none() && n > 1 {
            if let Some((last, rest)) = base.split_last() {
                hit = inflection_variants(last).into_iter().find_map(|variant| {
                    let candidate = rest
                        .iter()
                        .copied()
                        .chain(std::iter::once(variant.as_str()))
                        .collect::<Vec<_>>()
                        .join(" ");
                    try_candidate(dict, &candidate)
                        .filter(|(headword, _)| headword.chars().count() > base[0].chars().count())
                });
            }
        }

        if let Some((headword, definition)) = hit {
            if let Some(target) = cross_reference_target(&definition, &headword) {
                if let Some((hw2, def2)) = try_candidate(dict, &target) {
                    push_result(&mut results, hw2, def2);
                }
            }
            let base_forms = base_form_targets(&definition);
            if push_result(&mut results, headword, definition) && results.len() >= MAX_RESULTS {
                break 'outer;
            }
            for base in base_forms {
                if let Some((hw, def)) = try_candidate(dict, &base) {
                    if push_result(&mut results, hw, def) && results.len() >= MAX_RESULTS {
                        break 'outer;
                    }
                }
            }
        }

        // Independently of whether the exact/inflected form above resolved,
        // also try the single word with its case swapped - some
        // dictionaries carry genuinely separate entries that differ only by
        // case (the country "Japan" vs. the lacquer finish "japan", or the
        // element symbol "In" vs. the preposition "in"). Limited to n == 1:
        // for a multi-word candidate this hits the same longest-prefix
        // shadowing problem worked around above ("Tried to hide" resolves
        // to just "Tried", silently dropping " to hide", surfacing "tried"'s
        // own entry a second time under a capitalized headword) - and
        // single-word case pairs are the only case genuinely worth this.
        // The word's own dictionary form, from NaturalLanguage: an
        // inflected form that has an entry of its own ("containing",
        // "furnished") resolves exactly and would otherwise never lead to
        // the base word, and suffix stripping can't reach irregular forms
        // at all.
        if n == 1 {
            if let Some(form) = crate::lemma::base_form(phrase) {
                if let Some((hw, def)) = try_candidate(dict, &form) {
                    if push_result(&mut results, hw, def) && results.len() >= MAX_RESULTS {
                        break 'outer;
                    }
                }
            }
        }
        if n == 1 {
            if let Some(swapped) = case_variant(base[0]) {
                // DCSGetTermRangeInString does its own longest-prefix trie
                // match, so a case-swapped guess that isn't itself a real
                // headword can still "succeed" by matching a *different*,
                // longer-shared-prefix word instead of failing outright:
                // querying "Willed" (the swap of "willed") resolves to
                // "Wille" - an unrelated proper name that happens to share
                // a longer prefix with "Willed" than "Will" does - not the
                // "no match" you'd want for a query that was never meant to
                // be a real word. Requiring the resolved headword to be the
                // *same length* as the swapped candidate keeps genuine
                // exact matches ("Japan" <-> "japan") while rejecting a
                // shorter/longer prefix match like this one.
                if let Some((hw, def)) = try_candidate(dict, &swapped)
                    .filter(|(hw, _)| hw.chars().count() == swapped.chars().count())
                {
                    if push_result(&mut results, hw, def) && results.len() >= MAX_RESULTS {
                        break 'outer;
                    }
                }
            }
        }
        // Also unconditionally, a suffix-stripped inflection guess - even
        // when the exact form above already resolved. A regular inflection
        // DCS's own matching redirects to its base entry on its own often
        // enough that this rarely adds anything ("warned" already resolves
        // straight to "warn", so trying "warn" again here just re-finds the
        // same entry and dedups away) - but not always: "willed" is a real
        // headword in its own right (the adjective "～の意志のある", as in
        // "strong-willed") *as well as* the regular past tense of the verb
        // "will", and DCS has no reason to redirect a query that already
        // has a perfectly good match of its own. Limited to n == 1 for the
        // same longest-prefix-shadowing reason as the case swap above, and
        // to only the *first* variant that resolves (not every one, the
        // same restraint `hit.is_none()`'s own fallback above already
        // applies) - trying every heuristic suffix variant here surfaces
        // unrelated noise of its own: "willed"'s stem-strip guesses are
        // ["will", "wille"] in that order, and "wille" happens to be a real
        // (unrelated) proper-name headword in some dictionaries, which
        // would otherwise show up as a spurious extra card every time
        // "will" itself already resolved correctly.
        if n == 1 {
            let lowercase_query = base[0].chars().next().is_some_and(|c| c.is_lowercase());
            if let Some((hw, def)) = inflection_variants(base[0])
                .into_iter()
                .find_map(|variant| try_candidate(dict, &variant))
                // Same coincidental-collision shape as "wille" above, just
                // one where the guessed stem itself (not a later fallback
                // variant) happens to spell out a real headword: "nothing"
                // strips to "noth", which resolves cleanly (a full-length
                // match, so the case-swap fix above doesn't catch it) but
                // only because it happens to be an unrelated surname
                // ("Noth"). A guess resolving to *nothing but* a bare 人名/
                // 地名 stub is never what a suffix-stripped guess from an
                // ordinary lowercase word was actually looking for, so it's
                // dropped unless the word on screen was itself capitalized
                // (a real proper-noun hover, where that stub could be
                // exactly the right answer).
                .filter(|(_, def)| !(lowercase_query && is_bare_name_stub(def)))
            {
                if push_result(&mut results, hw, def) && results.len() >= MAX_RESULTS {
                    break 'outer;
                }
            }
        }
    }
    results
}
