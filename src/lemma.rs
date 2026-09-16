//! Dictionary form of an inflected word, via NaturalLanguage's `NLTagger`.
//!
//! Suffix stripping only gets so far: it can't turn "went" into "go", and
//! for "hosing" it can't tell that "hose" is right and "hos" (a real
//! abbreviation entry) is wrong. NLTagger's lemma scheme knows both, and
//! uses the surrounding words as context.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_foundation::{NSArray, NSString};
use objc2_natural_language::{NLTagSchemeLemma, NLTagger, NLTokenUnit};

thread_local! {
    // Building a tagger takes long enough to be worth keeping; it's only
    // ever used from the thread that created it.
    static TAGGER: RefCell<Option<Retained<NLTagger>>> = const { RefCell::new(None) };
}

/// The dictionary form of the first word of `phrase` - "containing" ->
/// "contain", "conditions" -> "condition", "went" -> "go" - or `None` when
/// the word is already in that form (or NaturalLanguage has no opinion).
/// The rest of the phrase is passed along as context, which is what lets
/// the tagger tell apart cases like "saw" the verb and "saw" the tool.
pub fn base_form(phrase: &str) -> Option<String> {
    let first_word = phrase.split_whitespace().next()?;
    TAGGER.with(|cell| {
        let mut cell = cell.borrow_mut();
        let tagger = match &*cell {
            Some(tagger) => tagger,
            None => {
                let schemes = NSArray::from_slice(&[unsafe { NLTagSchemeLemma }?]);
                let tagger =
                    unsafe { NLTagger::initWithTagSchemes(NLTagger::alloc(), &schemes) };
                cell.insert(tagger)
            }
        };
        let text = NSString::from_str(phrase);
        unsafe {
            tagger.setString(Some(&text));
            let scheme = NLTagSchemeLemma?;
            let tag =
                tagger.tagAtIndex_unit_scheme_tokenRange(0, NLTokenUnit::Word, scheme, std::ptr::null_mut())?;
            let lemma = tag.to_string();
            (!lemma.is_empty() && !lemma.eq_ignore_ascii_case(first_word)).then_some(lemma)
        }
    })
}
