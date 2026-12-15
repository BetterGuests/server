use super::name::go_upper;

const TD3_LENGTH: usize = 44;
const LINE2_KNOWN_HEAD: usize = 28;
const LINE2_DIGITS: [usize; 16] = [
    9, 13, 14, 15, 16, 17, 18, 19, 21, 22, 23, 24, 25, 26, 27, 43,
];

fn to_digit(character: u8) -> u8 {
    match character {
        b'O' | b'Q' | b'D' | b'U' => b'0',
        b'I' | b'L' => b'1',
        b'Z' => b'2',
        b'S' => b'5',
        b'B' => b'8',
        b'G' => b'6',
        other => other,
    }
}

fn to_letter(character: u8) -> u8 {
    match character {
        b'0' => b'O',
        b'1' => b'I',
        b'2' => b'Z',
        b'5' => b'S',
        b'8' => b'B',
        b'6' => b'G',
        other => other,
    }
}

fn keep_mrz(line: &str) -> String {
    go_upper(line)
        .chars()
        .filter(|character| {
            character.is_ascii_uppercase() || character.is_ascii_digit() || *character == '<'
        })
        .collect()
}

pub(super) fn repair_mrz(text: &str) -> String {
    let lines: Vec<String> = text
        .replace('\r', "")
        .split('\n')
        .map(keep_mrz)
        .filter(|line| !line.is_empty())
        .collect();
    let Some(index) = (1..lines.len())
        .rev()
        .find(|&index| lines[index].len() >= LINE2_KNOWN_HEAD + 2)
    else {
        return text.to_owned();
    };
    let first = lines[index - 1].as_bytes();
    let second = lines[index].as_bytes();
    if first.len() < 5 || first[0] != b'P' {
        return text.to_owned();
    }

    let mut line1 = [b'<'; TD3_LENGTH];
    line1[..5].copy_from_slice(&first[..5]);
    line1[1] = b'<';
    for position in [2, 3, 4] {
        line1[position] = to_letter(line1[position]);
    }

    let mut line2 = [b'<'; TD3_LENGTH];
    if second.len() >= TD3_LENGTH {
        line2.copy_from_slice(&second[..TD3_LENGTH]);
    } else {
        line2[..LINE2_KNOWN_HEAD].copy_from_slice(&second[..LINE2_KNOWN_HEAD]);
        line2[TD3_LENGTH - 2] = second[second.len() - 2];
        line2[TD3_LENGTH - 1] = second[second.len() - 1];
        let filler_run = &second[LINE2_KNOWN_HEAD..second.len() - 2];
        if filler_run.iter().all(|byte| b"<CKQ6".contains(byte)) {
            line2[TD3_LENGTH - 2] = b'<';
        }
    }
    for position in LINE2_DIGITS {
        line2[position] = to_digit(line2[position]);
    }
    for position in [10, 11, 12] {
        line2[position] = to_letter(line2[position]);
    }
    if line2[42] != b'<' {
        line2[42] = to_digit(line2[42]);
    }
    if line2[20] == b'0' {
        line2[20] = b'<';
    }
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&line1),
        String::from_utf8_lossy(&line2)
    )
}
