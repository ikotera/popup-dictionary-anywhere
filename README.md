# どこでもポップアップ辞書 / Popup Dictionary Anywhere

Screen-OCR version of [Mouse Dictionary](https://github.com/wtetsu/mouse-dictionary):
tap the trigger key and move the cursor over *any* on-screen text — not just
text inside a browser — and it OCRs the word/phrase to the right of the
cursor and shows its definition from any dictionary installed in
System Settings > Keyboard > Dictionary (via the same private
`DictionaryServices.framework` API Dictionary.app itself uses). The popup
updates live as you move the cursor, and appears up-and-left of it so it
never covers the text being captured. Tap the trigger again to switch it off.

It lives in the menu bar: left-click its icon for the settings panel, which
drops down beneath it (trigger key, dictionary, font, font size, open at
login, debug mode); right-click it to quit. The icon is ringed while the
popup is on and the capture/OCR pipeline is running.

## Install

```bash
./packaging/build_app.sh
cp -R "dist/Popup Dictionary Anywhere.app" /Applications/
```

Then open it from /Applications (it has no Dock icon - look for the book in
the menu bar) and grant three permissions in System Settings > Privacy &
Security, quitting (right-click the menu-bar icon) and reopening the app
afterwards:

- **Input Monitoring** - to see the trigger key and the cursor system-wide.
  Without it the event tap still installs, but only receives events
  addressed to this app, so the trigger works while the settings panel is
  open (the app is active then) and nowhere else.
- **Accessibility** - also asked for when watching for the trigger key.
- **Screen Recording** - to capture the strip of screen around the cursor.
  Without it the capture still succeeds but contains only the desktop
  picture, and the popup says so.

The settings panel shows which of the three are granted, with a button for
each pane. They're remembered per app *identity*, and the bundle is signed
ad hoc, so every rebuild means granting them again.

The first launch of a new build can also take a few minutes before the
first lookup: Vision's text recognizer has its model compiled for the
Neural Engine by a system daemon. The popup says "準備中です" meanwhile.

## Using it

- **Tap the trigger** (⌘ Command by default) to switch the popup on, move the
  cursor over words to look them up, and tap it again to switch it off.
  "Tap" means pressed and released on its own: ⌘C, ⌘V and other shortcuts
  don't toggle anything, because a key press while the trigger is held
  cancels it. Other trigger choices are ⌘⇧ Command+Shift and ⌃⌘
  Command+Control.
- **Tap the capture key** (⌥⌃ Option+Control by default) while the popup is
  showing to copy exactly what it displays to the clipboard, for reporting
  formatting bugs - a screenshot without a separate screen-capture tool.
  Taps the same way the trigger does; a beep confirms it (or signals
  there's nothing on screen to capture). Other choices are ⇧⌥ Shift+Option
  and ⇧⌃ Shift+Control - all Command-free, so a capture tap can never be
  mistaken for a trigger tap.
- **The menu-bar icon** is ringed (a circle around the book) whenever the
  popup is on, so it's clear the pipeline is running.
- **Settings** drop down from the menu-bar icon on a left click, the way the
  sound and Wi-Fi panels do. Edits are only applied by **設定を保存**;
  **キャンセル** discards them.
- **Quit** from the right-click menu on the menu-bar icon.
- **Debug mode** keeps the popup on screen continuously - pinned to the
  bottom-right, refreshed on a timer, regardless of the trigger key - and
  puts a status block above the definition: whether the popup is on, whether
  the trigger is down, how many events the tap has received and how many
  times macOS switched it off, which permissions are granted, whether the
  dictionary was found, what OCR read, and the update count and latency.
  Below the text it shows the captured strip with the OCR region boxed in
  red. It's the first thing to turn on when the trigger seems dead: an event
  count stuck at 0 means the tap isn't receiving anything (Accessibility),
  while a rising count with nothing on screen points at capture or lookup.

## How it works

1. `CGEventTap` (Session, listen-only) watches `FlagsChanged` (the trigger
   pressed/released), `MouseMoved`, and key/mouse presses - the last only to
   tell a trigger *tap* from a shortcut like ⌘C, which cancels it. macOS
   switches a tap off if its callback ever runs long, so the two
   `TapDisabled` events are handled by switching it straight back on;
   without that the app just stops responding to the trigger until it's
   relaunched. The tap only records the latest
   cursor position; steps 2-4 run on a background worker thread
   (`src/worker.rs`) that always works on the newest position, dropping
   any it didn't get to, so a slow step never builds up a backlog of stale
   positions. Finished results hop to the main thread for step 6.
2. While the popup is switched on, every mouse move grabs a thin horizontal strip
   around the cursor with `CGWindowListCreateImage`. While the cursor stays
   within the previous strip, that same rect is re-captured instead, and
   if its pixels haven't changed the previous OCR result is reused - OCR
   is the slowest step (~70 ms), so sliding along a line of static text
   costs only a capture (~20 ms) per update. The popup keeps well clear of
   the strip for that reason: its drop shadow reaches past its own frame,
   and any of it landing inside the strip changes those pixels every time
   the popup moves, which defeats the reuse and halves the update rate
   (~17/s instead of ~35/s, measured with `--bench-live`).
3. Runs Vision's `VNRecognizeTextRequest` (Accurate level, English) on the
   strip, then uses
   `VNRecognizedText.boundingBoxForRange(_:)` to get each word's on-image
   position and picks the word at/right of the cursor.
4. Looks up that word/phrase via `DCSGetTermRangeInString` +
   `DCSCopyTextDefinition` (only when the phrase under the cursor changes,
   and using at most its first 8 words), trying the whole phrase first and shrinking
   word-by-word from the right, collecting *every* distinct entry that
   resolves along the way rather than stopping at the first hit - so
   hovering "increased cost of borrowing" shows both "increased cost" and
   "increased", the way Mouse Dictionary stacks every match instead of
   just the longest. At each length it also tries a few inflection
   guesses (plural/verb-form stripping, plus British/American spelling
   swaps like our/or, ise/ize, yse/yze, re/er) on the phrase's first word -
   so "warned of" still finds a "warn of" phrasal-verb entry, and "tried
   to" still finds a "try to" phrasal-verb entry - and on the last word -
   so a trailing "catalysts" still finds "catalyst" - since Eijiro-style
   dictionaries don't always destem inflected forms on their own the way
   Apple's own dictionaries do. A single-word candidate is also tried with
   its case swapped, so hovering the capitalized proper noun "Japan" also
   turns up the distinct lowercase common-noun entry "japan" (a lacquer
   finish), and vice versa - some dictionaries have genuinely separate
   entries that differ only by case. And when a resolved entry is just a
   short "see also" stub pointing at a spelling variant (Eijiro renders
   this as e.g. "名 〈英〉＝<→honor>" for "honour"), that target is looked
   up too and its full definition shown instead of the empty stub.
   Likewise, when an entry notes that it's an irregular inflection of
   another word ("eatの過去形", "childの複数形", "good、wellの比較級"),
   those base forms are looked up and shown after it, since irregular forms
   can't be derived by suffix stripping.

   The hovered word's dictionary form is also looked up on its own, via
   NaturalLanguage's `NLTagger` lemma scheme (`src/lemma.rs`), so
   "containing" also shows "contain" and "distributed" also shows
   "distribute". That matters because those inflected forms have entries of
   their *own* here, so the lookup above resolves and never goes looking for
   the base word; and because the tagger reaches forms suffix stripping
   can't ("went" -> "go") and picks the right stem where a guess wouldn't
   ("hosing" -> "hose", not the abbreviation entry "hos"). It sees the rest
   of the phrase as context, which is how it tells apart cases like "saw".
   (`DCSCopyDefinitionMarkup`, the API that would give real structured
   XHTML instead of plain text, needs a `DCSCopyRecordsForSearchString`
   "record" rather than a string+range and segfaulted under every
   signature tried - undocumented private API, apparently unstable across
   macOS versions - so structure is instead re-derived client-side, see
   `src/format.rs`.)
5. Re-derives the plain-text definition's structure (`src/format.rs`) -
   always discarding DCSCopyTextDefinition's own leading echoed-headword
   line unconditionally rather than matching it against the headword we
   queried with, since DCS's own native inflection/case matching can
   resolve a query to a differently-spelled canonical entry (e.g. "blinked"
   resolves to the base verb "blink", "Nothing" resolves case-insensitively
   to "nothing") whose echoed line then wouldn't match our query text -
   the レベル/発音/変化/分節 header (レベル/＠/頻度 dropped, the rest shown
   as headword | pronunciation | syllable break on one line, inflection
   forms on the next). That echoed line is also what titles the entry - the
   *dictionary's* headword rather than the word OCR read, so hovering
   "conditions" titles it "condition". The body is laid out the way the
   *web* edition of 英辞郎 shows an entry:
   - a heading per meaning group + part of speech, from the
     `1-他動-1`-style markers - "1他動", "1自動", "1名", "2名・動" for
     "send"; just "名"/"他動" for a word with a single meaning group;
   - the senses numbered beneath their heading ("1.", "2.", ...), indented;
   - each example sentence on its own line, further indented, starting `・`;
   - 補 notes as ◆, and field tags in 《》 ("コ" -> "《コ》", "海事" ->
     "《海事》") like the web edition;
   - `<→word>` cross-references reduced to the word ("＝<→scend>" ->
     "＝scend").

   Entries that instead just number their senses plainly ("1 ...2...3...",
   no category letter at all) get numbered lines with no heading.

   Colors carry the same split: pink for the headword and the definition
   text proper, green for structure (part-of-speech headings, sense
   numbers), and a dimmed gray for everything supporting it - pronunciation,
   inflections, anything in brackets of any kind, examples, ◆ notes, 《》
   field tags, `＝` cross-references. Everything is set in FOT-Budo Std.
   The font is applied after the import rather than named in the HTML:
   AppKit's importer resolves other families (Helvetica, Hiragino Sans) but
   falls back to Times for this one, while `NSFont(name:)` finds it. Since
   the family ships only a Light weight, the headword can't actually come
   out bold - it's set larger instead. Rendered
   via `NSAttributedString(html:)` - whose HTML importer drops CSS margins,
   so indentation is done with `&nbsp;`.
6. Shows the definition in a small borderless, non-activating floating
   window up-and-left of the cursor, and hides it when Command is released.
   In `--debug` the captured strip is shown under the definition too, with
   the region OCR/lookup used boxed in red; normal mode shows the
   definition only. The window is sized from the label's own
   `NSCell.cellSize(forBounds:)` - i.e. asking whatever actually draws the
   text. The two obvious alternatives are both wrong here:
   `NSTextField.sizeToFit()` ignores wrapping (it reports one line's width,
   which clipped every definition long enough to wrap), and
   `NSAttributedString.boundingRect` measures the string on its own terms
   and comes out roughly twice the height the cell uses, leaving a large
   empty area under the text. Parsing the HTML and laying the text out
   only happen when the definition changes; moving over the same word just
   repositions the window. The popup sits above the capture strip so it
   never ends up in the next capture. Vision, the dictionary and AppKit's
   HTML importer are warmed up at launch, so the first trigger tap
   doesn't stall.

## Running from source

```bash
cargo build --release
./target/release/mouse-dict-ocr [dictionary-short-name]
```

The same app, minus the bundle: it still puts an icon in the menu bar, but
"open at login" needs the bundle (macOS registers a *bundle* as the login
item), and settings are stored under a different defaults domain than the
installed app's. It runs in the foreground until stopped: **Ctrl-C** in its
terminal, or `pkill -f mouse-dict-ocr` from another. `pgrep -fl
mouse-dict-ocr` lists instances still running - worth checking if the popup
stops updating, since a leftover instance holds the event tap and can block
another one's screen captures.

CLI overrides for a terminal run: a dictionary short name as the first
argument (or `MOUSE_DICT_NAME=<name>`), `--debug` for debug mode, and
`--fast-ocr` for Vision's Fast recognition level (~10 ms instead of ~70 ms
per OCR, less accurate on small or unusual fonts). With OCR reuse the
default Accurate level already updates about as often on static text
(~34-36 updates/s, ~32 ms average latency, measured with `--bench-live`
below); `--fast-ocr` mainly helps over text that keeps changing, such as
video or a scrolling log. Each override is also written to the settings.

## Debug mode

Turned on from the settings window, or with `--debug` from a terminal. For
watching OCR behave in real time rather than just glancing at a definition:

- The popup stays up for the whole session instead of hiding whenever
  OCR/lookup momentarily comes up empty.
- It's pinned to the bottom-right of the screen instead of following the
  cursor, so it doesn't get in the way of (or get covered by) what you're
  pointing at.
- It shows the captured strip, with the phrase OCR resolved boxed in red and
  a blue vertical line at the cursor's own position. Normal mode shows the
  definition only.

## Debugging without the trigger key

A modifier-key tap can't easily be synthesized for automated testing, so
there are a few one-shot debug modes that skip the key hook entirely:

```bash
# OCR + dictionary lookup at a single screen point (global/Quartz coords)
./target/release/mouse-dict-ocr --test-point X Y [dict-name]

# Dump every OCR'd line + bounding box in a rectangle, no lookup
./target/release/mouse-dict-ocr --test-region X Y W H

# OCR a PNG file and print the phrase picked at a normalized point
# (0..1, origin top-left) - no screen capture permission needed
./target/release/mouse-dict-ocr --test-image PNG NX NY

# Time each pipeline stage in isolation (capture, OCR on PNG, lookup of
# PHRASE, HTML, popup refresh)
./target/release/mouse-dict-ocr --bench PNG NX NY PHRASE

# Run the real worker + popup against a synthetic 120 Hz cursor sweep
# rightwards from (X, Y), optionally over PNG shown in a window there, and
# report popup updates/s and latency. A negative SECONDS holds the cursor
# still instead of sweeping, to leave one popup up for inspection.
./target/release/mouse-dict-ocr --bench-live X Y [SECONDS] [PNG]

# Print the size the popup measures for a word's definition
./target/release/mouse-dict-ocr --test-measure WORD

# Save a screen rect as PNG, in the same coordinates the pipeline uses
# (handy for screenshotting the popup itself)
./target/release/mouse-dict-ocr --save-capture X Y W H PATH

# Actually show the popup (with the debug overlay image) at a point and
# keep the app running for 10s so you can look at it
./target/release/mouse-dict-ocr --test-popup X Y [dict-name]

# Dump NSScreen layout (useful for multi-monitor position bugs)
./target/release/mouse-dict-ocr --test-screens

# Print the raw dictionary text and the badged HTML built from it
./target/release/mouse-dict-ocr --test-format WORD [dict-name]

# Look up every word in WORDLIST_FILE (one per line) and report any
# "<1-2 Han chars>-<digits>" run src/format.rs's marker parser doesn't
# recognize - a candidate for a part-of-speech category (like "定"/"不"/
# "連結"/"映画" were) it hasn't been told about yet. A whitelist is the
# only safe way to do this: inferring a marker from shape alone
# mis-parses ordinary text with the same shape by coincidence, e.g. a
# melting point of "-272.2℃" reads as "融点-27" (融点 = "melting point").
./target/release/mouse-dict-ocr --scan-markers WORDLIST_FILE [dict-name]
```

`--test-format` passes its `WORD` straight to the lookup, bypassing the
cleanup `word_and_phrase_at` (`src/ocr.rs`) applies to real OCR output,
where every symbol except apostrophes is turned into a space (so
`"called—and"` becomes `called and`, `well-known` becomes `well known`).
Unlike the live/`--test-point`/`--test-image` paths it won't resolve a word
with a symbol attached; pass the already-clean form to test lookups. A
side effect of that cleanup: dotted abbreviations like `U.S.` become `U S`.

```bash
# Open the settings window without the event tap
./target/release/mouse-dict-ocr --show-settings
```

Add `--debug` to `--test-popup` to see the debug-positioned/pinned popup,
and `--copy` to also exercise the clipboard capture path.

## Packaging

`packaging/build_app.sh` builds the binary, draws the icons
(`packaging/icon.swift` - one drawing used for both the app icon and the
white menu-bar glyph, which is also compiled into the binary as
`assets/menubar@2x.png`), writes `Info.plist` (with `LSUIElement` so there's
no Dock icon, and a `ja.lproj/InfoPlist.strings` carrying the Japanese app
name), and ad-hoc signs the result into `dist/`.

## Known limitations

- The app is ad-hoc signed, not notarized, so macOS may need "Open anyway"
  in System Settings > Privacy & Security on first launch.
- Uses the deprecated `CGWindowListCreateImage` rather than
  ScreenCaptureKit, for a simple synchronous one-shot capture, and the
  deprecated `NSImage.lockFocus`/`unlockFocus` pair to draw the debug
  overlay. Both still work as of macOS 26, but Apple may remove them
  eventually; their deprecation warnings are silenced at those two spots
  (`src/capture.rs`, `src/popup.rs`) so the build stays clean, which also
  means a *new* deprecation there won't be silent - check those comments if
  either API stops working.
- The capture strip is 60pt tall (±30pt around the cursor) and starts 120pt
  left of the cursor for word-boundary context, extending 580pt to its
  right; a very large font or a very long word entirely to the left of
  that margin can still get truncated by OCR. Neighbouring lines that fall
  inside the taller strip are fine: the line nearest the cursor is picked.
- Only tested against horizontal, left-to-right text.
- Multi-monitor positioning assumes the popup only ever needs to be clamped
  to the screen the cursor is currently on; the Quartz->Cocoa Y flip is
  anchored to whichever `NSScreen` has origin `(0, 0)` (the true primary
  display), not `NSScreen.mainScreen` — with "Displays have separate
  Spaces" on, `mainScreen` tracks keyboard focus and can silently point at
  a different monitor than the cursor's.
- The formatter (`src/format.rs`) recognizes an Eijiro-style category
  marker in three shapes: numbered (`名-1`, `自動-2`, ...); bare and
  followed by a space, for a single-sense entry/group that doesn't number
  it (`名 ...`, `他動 ...`); or with a leading sense-*group* number for a
  word with multiple top-level meaning groups (`1-他動-1`, `1-名`, ...,
  "send" being the prototypical example). The bare form's disambiguator is
  the following space - a 1-character category like `動` is otherwise
  indistinguishable from the same character occurring naturally inside
  ordinary text (e.g. inside `人事異動`, where it's followed by more
  text/particles, never a space) - so it also only needs to be one of the
  fixed, enumerated categories in `SENSE_MARKERS_1CHAR` / `SENSE_MARKERS_2CHAR`;
  the grouped form's `<digits>-` prefix is unambiguous on its own (ordinary
  prose doesn't contain that shape) and needs no following space. A
  category outside the enumerated list (an uncommon or dictionary-specific
  one) is left as plain inline text rather than styled - safe, just
  unstyled - and if its *last* character happens to itself be one of the
  enumerated categories (as `代名`'s `名` did until `代名` was added to the
  list), that trailing character alone could get mistakenly styled with
  the rest of the unrecognized category left dangling in front of it as
  plain text; adding the missing category to the list is the fix. Two
  categories joined by `・` under one sense (`2-名・動`) are read as the
  single heading "2名・動".
- A field tag is recognized as a short (<= 4 character) kanji/katakana run
  followed by a space at the *start* of a sense, which is what lets it be
  told apart from the definition itself (Japanese text has no spaces
  otherwise). So a tag that appears mid-sense isn't wrapped in 《》 - in
  "hos"'s `略-2 high output stoma, 医 多排せつ量ストーマ` the 医 stays
  plain, because the sense starts with the expansion instead.
- The plain "1 ...2...3..." sense-numbering fallback (for entries with no
  category letter at all, like idiom entries such as "ahead of") only
  engages when the very first character of the body is literally "1" -
  and once engaged, treats the *next expected integer* appearing anywhere
  in the running text as the next sense boundary. A coincidental number in
  an example sentence that happens to equal the next expected sense number
  can be mistaken for a sense break; rare in practice, but a known
  false-positive risk of this heuristic.
- The header-field scanner treats a phrase's first line as its
  レベル/発音/＠/変化/分節 header and everything after that line's `\n` as
  body; an entry format that puts real content on that first line without
  a `\n` before the actual definition (none observed so far) would get
  misread the same way the old whole-text-scan approach used to fail for
  every entry with no numbered sense marker.
- The Japanese→English/British-American spelling-swap heuristics
  (`inflection_variants`, `spelling_variants` in `src/dcs.rs`) are cheap
  suffix substitutions, not a real stemmer or spelling table - they can
  occasionally produce a nonsense candidate string, which is harmless
  (it just fails to resolve) but means the fallback list isn't exhaustive
  in either direction.
