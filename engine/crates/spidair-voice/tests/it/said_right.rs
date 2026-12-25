//! What the listener hears says what the text says: numbers keep their value, words with a slash are words, and a
//! sentence keeps its end.

use spidair_voice::speech::{pass, sentences};

fn check(cases: &[(&str, &str)]) {
    for (text, said) in cases {
        assert_eq!(pass(text), *said, "{text}");
    }
}

#[test]
fn numbers_keep_their_value() {
    check(&[
        ("The change is -5 percent", "The change is minus five percent"),
        ("Growth was −20%.", "Growth was minus twenty percent."),
        ("It took .5 seconds.", "It took zero point five seconds."),
        ("Down to (-.5).", "Down to minus zero point five."),
        ("Tests 1,2 and 3,4 failed.", "Tests one, two and three, four failed."),
        ("Load 1.5,2 now.", "Load one point five, two now."),
        (
            "It has 1,250,000 rows.",
            "It has one million two hundred fifty thousand rows.",
        ),
        ("Not 1250,000 rows.", "Not one thousand two hundred fifty, zero rows."),
        ("It costs $12.", "It costs twelve dollars."),
        ("It costs $1.", "It costs one dollar."),
        (
            "It costs $.1 or -$5.50 today.",
            "It costs zero point one dollars or minus five point five zero dollars today.",
        ),
        ("Wait ...5 seconds.", "Wait five seconds."),
        ("It is 35.5% done.", "It is thirty five point five percent done."),
        ("Up 1,250% now.", "Up one thousand two hundred fifty percent now."),
        ("The x% rule.", "The x rule."),
    ]);
}

#[test]
fn words_with_a_slash_are_words_and_paths_are_files() {
    check(&[
        ("Use tabs and/or spaces.", "Use tabs and or spaces."),
        ("10/12 tests passed.", "ten of twelve tests passed."),
        ("All 12/12 passed.", "All twelve of twelve passed."),
        ("The service runs 24/7.", "The service runs twenty four seven."),
        ("Check the TCP/IP setup.", "Check the TCP IP setup."),
        ("Due 24/12/2026.", "Due twenty four twelve two thousand twenty six."),
        ("See src/main.rs:12.", "See the file main dot r s."),
        ("See a/b/lib now.", "See the file lib now."),
        ("See /etc/hosts now.", "See the file hosts now."),
        ("See ~/notes/12 now.", "See the file twelve now."),
        ("See ./tools/run now.", "See the file run now."),
        (r"See C:\Users\me\notes.txt now.", "See the file notes dot txt now."),
        (r"See C:\Users now.", "See the file Users now."),
        ("See nas:/etc/hosts now.", "See the file hosts now."),
        ("Use redis://nas now.", "Use redis nas now."),
        ("Pick mode:on/off now.", "Pick mode on off now."),
    ]);
}

#[test]
fn a_sentence_that_ends_in_a_quote_an_emphasis_or_an_address_keeps_its_end() {
    for (text, first) in [
        ("**The build passed.** Two tests are slow.", "The build passed."),
        ("He said \"it works.\" Then he left.", "He said it works."),
        ("See https://x.io/docs. Then run it.", "See a link."),
        ("Is it https://x.io/docs? Then run it.", "Is it a link?"),
        ("See **https://x.io/docs.** Then run it.", "See a link."),
        ("It works (on Linux). Then run it.", "It works on Linux."),
    ] {
        let said = sentences(&pass(text));
        assert_eq!((said.len(), said[0].as_str()), (2, first), "{text}: {said:?}");
    }
    check(&[
        ("Open https://x.io/a now.", "Open a link now."),
        ("Open https://x.io/a` or `b` now.", "Open a link or b now."),
        ("It works (on Linux) now.", "It works on Linux now."),
        ("Use (this)that now.", "Use this that now."),
        ("The \"quoted\" word stays.", "The quoted word stays."),
    ]);
}

#[test]
fn accented_letters_and_curly_apostrophes_are_said() {
    check(&[
        ("It’s done and I don’t see errors.", "It's done and I don't see errors."),
        ("José opened the café.", "Jose opened the cafe."),
    ]);
}
