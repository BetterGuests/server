use std::sync::LazyLock;

use regex::{Captures, Regex};
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;

pub const NOTICE: &str = "Keep contact details and payments on Better Guests. Remove any phone number, email, link, social handle or payment app.";

const PHONE_DIGITS: usize = 10;
const LOCAL_PHONE_DIGITS: usize = 7;
const INTERNATIONAL_DIGITS: usize = 8;
const DRAFT_DIGITS: usize = 5;

const NUMBER_WORD: &str = "(?:zero|one|two|three|four|five|six|seven|eight|nine)";
const SPELLED_DOT: &str =
    r"(?:(?-u:\s)*[\(\[\{](?-u:\s)*dot(?-u:\s)*[\)\]\}](?-u:\s)*|(?-u:\s)+dot(?-u:\s)+)";
const SPELLED_AT: &str =
    r"(?:(?-u:\s)*@(?-u:\s)*|(?-u:\s)*[\(\[\{](?-u:\s)*at(?-u:\s)*[\)\]\}](?-u:\s)*)";
const LINK_ENDING: &str = "(?:com|net|org|io|co|app|info|biz|ly|gg|rentals|vacations|us|me|ca|uk|xyz|travel|stay|homes|villas|site|online|dev|page|link|club|vip|fun|cc|tv)";

fn compiled(source: String) -> Regex {
    Regex::new(&source).expect("contact pattern")
}

static NUMBER_WORD_RUN: LazyLock<Regex> =
    LazyLock::new(|| compiled(format!(r"(?-u:\b){NUMBER_WORD}+(?-u:\b)")));
static SINGLE_NUMBER: LazyLock<Regex> = LazyLock::new(|| compiled(NUMBER_WORD.into()));
static LETTER_O_AS_ZERO: LazyLock<Regex> =
    LazyLock::new(|| compiled(r"([0-9](?-u:\s|[\-.])?)(?:oh|o)((?-u:\s|[\-.])?[0-9])".into()));
static SPOKEN_DASH: LazyLock<Regex> =
    LazyLock::new(|| compiled(r"(?-u:\b)(?:dash|hyphen|dot)(?-u:\b)".into()));

static NOT_PHONE_NUMBERS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?-u:\b)20[0-9]{2}-[0-9]{1,2}-[0-9]{1,2}(?-u:\b)",
        r"(?-u:\b)(?:0?[1-9]|1[0-2])[\-./](?:0?[1-9]|[12][0-9]|3[01])[\-./](?:20)?[0-9]{2}(?-u:\b)",
        r"(?-u:\b)(?:0?[1-9]|1[0-2])/(?:0?[1-9]|[12][0-9]|3[01])(?-u:\b)",
        r"(?-u:\b)[0-9]{1,2}:[0-9]{2}(?-u:\b)",
        r"\$(?-u:\s)?(?:[0-9]{1,3}(?:,[0-9]{3})+|[0-9]{1,6})(?:\.[0-9]{2})?(?-u:\b)",
    ]
    .iter()
    .map(|source| compiled((*source).into()))
    .collect()
});

static DIGIT_RUN: LazyLock<Regex> = LazyLock::new(|| {
    compiled(r"\+?[0-9](?:(?:(?-u:\s)|[\-.()\[\]_/\\*|,~·•–—:]){0,3}[0-9])+".into())
});
static LOCAL_SHAPE: LazyLock<Regex> = LazyLock::new(|| {
    compiled(r"^[2-9][0-9]{2}(?:(?-u:\s)|[\-.]){0,3}(?:[0-9]{2}[1-9][0-9]|[0-9]{3}[1-9])$".into())
});
static OWN_LINK: LazyLock<Regex> = LazyLock::new(|| {
    compiled(r"(?:https?://)?(?:www\.)?(?-u:\b)better-guests\.com(?:/[^\t\n\f\r ]*)?".into())
});

static CONTACT_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        format!(r"[a-z0-9._%+\-]+{SPELLED_AT}[a-z0-9\-]+(?:\.|{SPELLED_DOT})[a-z]{{2,}}"),
        r"(?-u:\b)(?:g-?mail|yahoo|hotmail|outlook|icloud|aol|msn|gmx|zoho|yandex|comcast|proton ?mail)(?-u:\b)".into(),
        r"(?-u:\b)(?:https?://|www\.)[^\t\n\f\r ]+".into(),
        format!(r"(?-u:\b)[a-z0-9\-]+(?:\.|{SPELLED_DOT}){LINK_ENDING}(?-u:\b)"),
        r"(?-u:\b)(?:wa|t|m)\.me(?-u:\b)".into(),
        r"(?:^|(?-u:\s)|[(:])@[a-z0-9_.]{3,}".into(),
        r"\$[a-z][a-z0-9_\-]{2,}".into(),
    ]
    .into_iter()
    .map(compiled)
    .collect()
});

static OFF_PLATFORM_NAMES: LazyLock<Regex> = LazyLock::new(|| {
    compiled(
        concat!(
            r"(?-u:\b)(?:venmo|zelle|pay ?pal|cash ?app|apple ?pay|google ?pay|western union|money ?gram|wire transfer|bitcoin|crypto|",
            r"whats ?app|telegram|signal app|(?:on|my) signal|discord|viber|skype|kik|line app|linkedin|twitter|instagram|(?:on|my) (?:insta|ig|snap|fb|tt)|insta:|facebook|snap ?chat|tik ?tok|we ?chat|face ?time|",
            r"air ?bnb|vrbo|booking\.com|expedia|furnished ?finder)(?-u:\b)",
        )
        .into(),
    )
});

static FAMILY_NAME: LazyLock<Regex> = LazyLock::new(|| compiled(r"(?-u:\b)zelle(?-u:\b)".into()));
static SPACED_LETTERS: LazyLock<Regex> =
    LazyLock::new(|| compiled(r"(?-u:\b)(?:[a-z][ .\-_*]){3,}[a-z](?-u:\b)".into()));
static LETTER_SPACING: LazyLock<Regex> = LazyLock::new(|| compiled(r"[ .\-_*]".into()));
static ANY_LETTER: LazyLock<Regex> = LazyLock::new(|| compiled(r"\p{L}".into()));
static TRAILING_DIGITS: LazyLock<Regex> =
    LazyLock::new(|| compiled(r"[0-9](?:[0-9]|(?-u:\s)|[\-.()])*$".into()));

pub fn found(text: &str) -> bool {
    let normalized = normalize(text);
    let plain = OWN_LINK.replace_all(&normalized, " ");
    has_phone_number(&spell_digits(&plain))
        || CONTACT_PATTERNS
            .iter()
            .any(|pattern| pattern.is_match(&plain))
        || OFF_PLATFORM_NAMES.is_match(&plain)
        || OFF_PLATFORM_NAMES.is_match(&join_spaced_letters(&plain))
}

pub fn found_in_name(name: &str) -> bool {
    found(&FAMILY_NAME.replace_all(&normalize(name), " "))
}

pub fn found_across<S: AsRef<str>>(earlier_newest_first: &[S], latest: &str) -> bool {
    if !is_number_piece(latest) {
        return false;
    }
    let mut joined = spell_digits(&normalize(latest));
    for earlier in earlier_newest_first {
        let earlier = earlier.as_ref();
        let digits = spell_digits(&normalize(earlier));
        let whole = is_number_piece(earlier);
        let piece = if whole {
            digits.trim()
        } else {
            TRAILING_DIGITS
                .find(&digits)
                .map_or("", |found| found.as_str().trim())
        };
        joined = format!("{piece} {joined}");
        if has_phone_number(&joined) {
            return true;
        }
        if !whole {
            break;
        }
    }
    false
}

pub fn is_number_piece(text: &str) -> bool {
    let digits = spell_digits(&normalize(text));
    digits.bytes().any(|byte| byte.is_ascii_digit()) && !ANY_LETTER.is_match(&digits)
}

pub fn leaks_while_typing(draft: &str) -> bool {
    found(draft)
        || is_number_piece(draft)
        || draft.contains('@')
        || phone_candidates(&spell_digits(&normalize(draft)))
            .iter()
            .any(|run| count_digits(run) >= DRAFT_DIGITS)
}

fn normalize(text: &str) -> String {
    text.nfkc()
        .filter(|&character| {
            !matches!(
                get_general_category(character),
                GeneralCategory::Format
                    | GeneralCategory::NonspacingMark
                    | GeneralCategory::EnclosingMark
            )
        })
        .collect::<String>()
        .to_lowercase()
}

fn digit_value(word: &str) -> &'static str {
    match word {
        "zero" => "0",
        "one" => "1",
        "two" => "2",
        "three" => "3",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "seven" => "7",
        "eight" => "8",
        _ => "9",
    }
}

fn spell_digits(text: &str) -> String {
    let mut text = NUMBER_WORD_RUN
        .replace_all(text, |run: &Captures<'_>| {
            SINGLE_NUMBER
                .replace_all(&run[0], |word: &Captures<'_>| digit_value(&word[0]))
                .into_owned()
        })
        .into_owned();
    loop {
        let next = LETTER_O_AS_ZERO
            .replace_all(&text, "${1}0${2}")
            .into_owned();
        if next == text {
            break;
        }
        text = next;
    }
    SPOKEN_DASH.replace_all(&text, "-").into_owned()
}

fn phone_candidates(text: &str) -> Vec<String> {
    let mut text = text.to_owned();
    for pattern in NOT_PHONE_NUMBERS.iter() {
        text = pattern.replace_all(&text, " # ").into_owned();
    }
    DIGIT_RUN
        .find_iter(&text)
        .map(|run| run.as_str().to_owned())
        .collect()
}

fn has_phone_number(text: &str) -> bool {
    phone_candidates(text).iter().any(|run| {
        let digits = count_digits(run);
        if digits >= PHONE_DIGITS {
            true
        } else if run.starts_with('+') {
            digits >= INTERNATIONAL_DIGITS
        } else {
            digits == LOCAL_PHONE_DIGITS && LOCAL_SHAPE.is_match(run)
        }
    })
}

fn count_digits(text: &str) -> usize {
    text.bytes().filter(u8::is_ascii_digit).count()
}

fn join_spaced_letters(text: &str) -> String {
    SPACED_LETTERS
        .replace_all(text, |spaced: &Captures<'_>| {
            LETTER_SPACING.replace_all(&spaced[0], "").into_owned()
        })
        .into_owned()
}

#[cfg(test)]
mod tests;
