use std::sync::LazyLock;

use regex::Regex;

use super::{NameVerdict, is_letter};

const MIN_NAME_WORDS: usize = 2;
const MAX_NAME_WORDS: usize = 6;

static COLUMN_GAP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\t\n\f\r ]{2,}|\t").expect("column pattern"));

fn name_tokens(name: &str) -> Vec<&str> {
    name.split(|character: char| character.is_whitespace() || matches!(character, '.' | ','))
        .filter(|word| !word.is_empty())
        .collect()
}

fn same_character(left: char, right: char) -> bool {
    if left == right {
        return true;
    }
    if matches!(left, 'ı' | 'İ') || matches!(right, 'ı' | 'İ') {
        return false;
    }
    left.to_lowercase().eq(right.to_lowercase()) || left.to_uppercase().eq(right.to_uppercase())
}

fn equal_fold(left: &str, right: &str) -> bool {
    left.chars().count() == right.chars().count()
        && left
            .chars()
            .zip(right.chars())
            .all(|(left, right)| same_character(left, right))
}

fn agrees(left: Option<&&str>, right: Option<&&str>) -> bool {
    matches!((left, right), (Some(left), Some(right)) if equal_fold(left, right))
}

pub fn compare_names(expected: &str, found: &str) -> NameVerdict {
    let (want, got) = (name_tokens(expected), name_tokens(found));
    let first_agrees = agrees(want.first(), got.first());
    let last_agrees = agrees(want.last(), got.last());
    match (first_agrees, last_agrees) {
        (true, true) => NameVerdict::Match,
        (false, true) => NameVerdict::LookCloser,
        _ => NameVerdict::NoMatch,
    }
}

fn verdict_rank(verdict: NameVerdict) -> u8 {
    match verdict {
        NameVerdict::Match => 3,
        NameVerdict::LookCloser => 2,
        NameVerdict::NoMatch => 1,
        NameVerdict::NotFound => 0,
    }
}

fn shared_full_words(expected: &[&str], candidate: &[&str]) -> usize {
    candidate
        .iter()
        .filter(|word| word.chars().count() >= 2)
        .filter(|word| expected.iter().any(|wanted| equal_fold(word, wanted)))
        .count()
}

fn name_like(line: &str) -> String {
    let cleaned: String = line
        .chars()
        .map(|character| {
            if is_letter(character) || matches!(character, '.' | '-' | '\'') {
                character
            } else {
                ' '
            }
        })
        .collect();
    cleaned
        .split_whitespace()
        .filter(|word| word.chars().any(is_letter))
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_expected_word(word: &str, expected: &[&str]) -> bool {
    shared_full_words(expected, &name_tokens(word)) > 0
}

struct Candidate {
    name: String,
    verdict: NameVerdict,
    shared: usize,
    words: usize,
}

impl Candidate {
    fn beats(&self, other: &Candidate) -> bool {
        let (mine, theirs) = (verdict_rank(self.verdict), verdict_rank(other.verdict));
        if mine != theirs {
            return mine > theirs;
        }
        if self.shared != other.shared {
            return self.shared > other.shared;
        }
        self.words < other.words
    }
}

fn best_run_in(column: &str, expected: &str, want: &[&str], best: &mut Candidate) {
    let line = name_like(column);
    let words: Vec<&str> = line.split_whitespace().collect();
    for from in 0..words.len() {
        let starts_on_name = is_expected_word(words[from], want);
        let longest = words.len().min(from + MAX_NAME_WORDS);
        for to in from + MIN_NAME_WORDS..=longest {
            if !starts_on_name && !is_expected_word(words[to - 1], want) {
                continue;
            }
            let name = words[from..to].join(" ");
            let candidate = Candidate {
                verdict: compare_names(expected, &name),
                shared: shared_full_words(want, &name_tokens(&name)),
                words: to - from,
                name,
            };
            if candidate.beats(best) {
                *best = candidate;
            }
        }
    }
}

pub fn find_name(text: &str, expected: &str) -> (String, NameVerdict) {
    let want = name_tokens(expected);
    if want.is_empty() {
        return (String::new(), NameVerdict::NotFound);
    }
    let mut best = Candidate {
        name: String::new(),
        verdict: NameVerdict::NotFound,
        shared: 0,
        words: 0,
    };
    for line in text.split('\n') {
        for column in COLUMN_GAP.split(line) {
            best_run_in(column, expected, &want, &mut best);
        }
    }
    (best.name, best.verdict)
}
