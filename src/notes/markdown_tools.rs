use super::native::Control;
use windows::Win32::UI::Controls::RichEdit::CHARRANGE;

pub(super) struct Edit {
    pub range: CHARRANGE,
    pub text: String,
    pub selection: CHARRANGE,
}

pub(super) fn edit(control: &Control, action: &str, formatted: bool) -> Option<Edit> {
    let range = control.selection();
    let current = control.range_text(range);
    let selected = if formatted && current.is_empty() {
        match action {
            "bold" | "italic" | "strike" => "文字",
            "code" => "代码",
            _ => "",
        }
    } else {
        &current
    };
    let edit = match action {
        "bold" => wrap(range, selected, "**", "**"),
        "italic" => wrap(range, selected, "*", "*"),
        "strike" => wrap(range, selected, "~~", "~~"),
        "code" => code(range, selected),
        "heading" | "bullet" | "numbered" | "check" => lines(control, range, action),
        _ => return None,
    };
    Some(edit)
}

pub(super) fn count(text: &str) -> i32 {
    text.encode_utf16().count() as i32
}

fn wrap(range: CHARRANGE, selected: &str, before: &str, after: &str) -> Edit {
    let start = range.cpMin + count(before);
    Edit {
        range,
        text: format!("{before}{selected}{after}"),
        selection: CHARRANGE {
            cpMin: start,
            cpMax: start + count(selected),
        },
    }
}

fn code(range: CHARRANGE, text: &str) -> Edit {
    let ticks = text
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default()
        + 1;
    if text.contains('\n') {
        let fence = "`".repeat(ticks.max(3));
        return wrap(
            range,
            text,
            &format!("\n{fence}\n"),
            &format!("\n{fence}\n"),
        );
    }
    let fence = "`".repeat(ticks);
    if text.starts_with('`') || text.ends_with('`') {
        wrap(range, text, &format!("{fence} "), &format!(" {fence}"))
    } else {
        wrap(range, text, &fence, &fence)
    }
}

pub(super) fn byte_offset(text: &str, units: i32) -> usize {
    let mut remaining = units;
    for (index, character) in text.char_indices() {
        if remaining <= 0 {
            return index;
        }
        remaining -= character.len_utf16() as i32;
    }
    text.len()
}

fn lines(control: &Control, selection: CHARRANGE, action: &str) -> Edit {
    let source = control.text();
    let start = byte_offset(&source, selection.cpMin);
    let end = byte_offset(&source, selection.cpMax);
    let start_line = source[..start].rfind('\n').map_or(0, |index| index + 1);
    let end_line = if end > start && source.as_bytes()[end - 1] == b'\n' {
        end - 1
    } else {
        source[end..]
            .find('\n')
            .map_or(source.len(), |index| end + index)
    };
    let position = count(&source[..start_line]);
    let mut text = String::new();
    let mut caret = position;
    for (index, line) in source[start_line..end_line].split('\n').enumerate() {
        if index != 0 {
            text.push('\n');
        }
        let (indent, content) =
            line.split_at(line.len() - line.trim_start_matches([' ', '\t']).len());
        let old = marker(content);
        let prefix = match action {
            "heading" => "# ".into(),
            "bullet" => "- ".into(),
            "numbered" => format!("{}. ", index + 1),
            "check" => "- [ ] ".into(),
            _ => unreachable!(),
        };
        text.push_str(indent);
        text.push_str(&prefix);
        text.push_str(&content[old..]);
        if index == 0 {
            let offset = selection.cpMin - position - count(indent) - old as i32;
            caret += count(indent) + count(&prefix) + offset.max(0);
        }
    }
    let last = position + count(&text);
    let selection = if selection.cpMin == selection.cpMax {
        CHARRANGE {
            cpMin: caret.min(last),
            cpMax: caret.min(last),
        }
    } else {
        CHARRANGE {
            cpMin: position,
            cpMax: last,
        }
    };
    Edit {
        range: CHARRANGE {
            cpMin: position,
            cpMax: count(&source[..end_line]),
        },
        text,
        selection,
    }
}

fn marker(line: &str) -> usize {
    for prefix in ["- [ ] ", "- [x] ", "- [X] ", "* ", "- ", "+ "] {
        if line.starts_with(prefix) {
            return prefix.len();
        }
    }
    let length = line.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=9).contains(&length) && matches!(line.get(length..length + 2), Some(". " | ") ")) {
        return length + 2;
    }
    let hashes = line.bytes().take_while(|byte| *byte == b'#').count();
    if (1..=6).contains(&hashes) && line.as_bytes().get(hashes) == Some(&b' ') {
        return hashes + 1;
    }
    0
}

pub(super) fn link_label(label: &str) -> String {
    let mut escaped = String::new();
    for character in label.chars() {
        if character.is_ascii_punctuation() {
            escaped.push('\\');
        }
        escaped.push(if matches!(character, '\r' | '\n') {
            ' '
        } else {
            character
        });
    }
    escaped
}
