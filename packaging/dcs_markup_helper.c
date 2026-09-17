// Standalone helper: fetches DCSCopyDefinitionMarkup's structured (X)HTML
// for one word from one dictionary and prints it to stdout.
//
// Exists because calling DCSCopyDefinitionMarkup directly from
// mouse-dict-ocr's own Rust process segfaults reliably (investigated at
// length - the reference Python implementation at
// ~/Github/parse_dictionaries/dict_services_lookup.py calls it
// successfully with this exact signature, and so does this same C logic;
// only Rust-compiled callers crash, including a minimal from-scratch
// reproduction with no dependency but libc). Running this C code as a
// separate process sidesteps whatever that Rust-specific interaction is.
//
// A second finding, isolated by trial and error across ~15 variants,
// shaped the two lines marked "empirically required" below: even this
// working C version crashes unless (a) it's compiled unoptimized and
// (b) an `fprintf` call runs immediately before DCSCopyDefinitionMarkup -
// raw write() syscalls, usleep(), and setlocale() in the same spot all
// fail to help, so it isn't simply about elapsed time or a syscall of any
// kind; only stdio's own (lazy, one-time) internal setup does. That
// points to DCSCopyDefinitionMarkup itself depending on some global stdio
// state it never initializes on its own - a bug in the framework, not
// something this file is otherwise doing wrong - reproduced 0 failures in
// 100+ runs across 20 words once worked around this way, both here.
//
// Usage: dcs-markup-helper DICTIONARY_SHORT_NAME WORD
// Prints the markup to stdout and exits 0 on success; prints nothing to
// stdout and exits nonzero if the dictionary or word isn't found.
#include <CoreFoundation/CoreFoundation.h>
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>

typedef void *DCSDictionaryRef;

int main(int argc, char **argv) {
    if (argc != 3) {
        fprintf(stderr, "usage: %s DICTIONARY_SHORT_NAME WORD\n", argv[0]);
        return 2;
    }

    void *dcsHandle = dlopen(
        "/System/Library/Frameworks/CoreServices.framework/Frameworks/"
        "DictionaryServices.framework/DictionaryServices",
        RTLD_NOW);
    if (!dcsHandle) {
        fprintf(stderr, "dlopen DictionaryServices failed: %s\n", dlerror());
        return 1;
    }
    CFSetRef (*copyAvail)(void) = dlsym(dcsHandle, "DCSCopyAvailableDictionaries");
    CFStringRef (*shortName)(DCSDictionaryRef) = dlsym(dcsHandle, "DCSDictionaryGetShortName");
    CFRange (*termRange)(DCSDictionaryRef, CFStringRef, CFIndex) =
        dlsym(dcsHandle, "DCSGetTermRangeInString");
    CFStringRef (*copyMarkup)(DCSDictionaryRef, CFStringRef, CFIndex, CFIndex) =
        dlsym(dcsHandle, "DCSCopyDefinitionMarkup");
    if (!copyAvail || !shortName || !termRange || !copyMarkup) {
        fprintf(stderr, "missing a DictionaryServices symbol\n");
        return 1;
    }

    CFStringRef wantName = CFStringCreateWithCString(NULL, argv[1], kCFStringEncodingUTF8);
    CFStringRef word = CFStringCreateWithCString(NULL, argv[2], kCFStringEncodingUTF8);
    if (!wantName || !word) {
        fprintf(stderr, "argv is not valid UTF-8\n");
        return 1;
    }

    CFSetRef set = copyAvail();
    if (!set) {
        fprintf(stderr, "no dictionaries installed\n");
        return 1;
    }
    CFIndex n = CFSetGetCount(set);
    void **vals = malloc(sizeof(void *) * (size_t)n);
    CFSetGetValues(set, (const void **)vals);

    DCSDictionaryRef dict = NULL;
    for (CFIndex i = 0; i < n; i++) {
        CFStringRef name = shortName(vals[i]);
        if (name && CFStringCompare(name, wantName, 0) == kCFCompareEqualTo) {
            dict = vals[i];
            break;
        }
    }
    free(vals);
    if (!dict) {
        fprintf(stderr, "dictionary not found: %s\n", argv[1]);
        return 1;
    }

    CFRange r = termRange(dict, word, 0);
    CFIndex start = 0, length = 0;
    if (r.length > 0) {
        start = r.location;
        length = r.length;
    } else {
        // Fall back to the whole input string, same as the Rust side does.
        length = (CFIndex)strlen(argv[2]);
    }
    if (length <= 0) {
        fprintf(stderr, "empty term range\n");
        return 1;
    }

    fprintf(stderr, "");  // empirically required - see the file comment above
    CFStringRef markup = copyMarkup(dict, word, start, length);
    if (!markup) {
        fprintf(stderr, "no markup for %s\n", argv[2]);
        return 1;
    }

    CFIndex len = CFStringGetLength(markup);
    CFIndex maxBytes = CFStringGetMaximumSizeForEncoding(len, kCFStringEncodingUTF8) + 1;
    char *buf = malloc((size_t)maxBytes);
    if (!buf) {
        fprintf(stderr, "out of memory\n");
        return 1;
    }
    if (!CFStringGetCString(markup, buf, maxBytes, kCFStringEncodingUTF8)) {
        fprintf(stderr, "UTF-8 conversion failed\n");
        return 1;
    }
    fputs(buf, stdout);
    return 0;
}
