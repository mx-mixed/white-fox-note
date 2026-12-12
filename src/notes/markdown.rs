use std::ops::Range;

pub(super) fn difference<'a>(old: &str, new: &'a str) -> Option<(Range<usize>, &'a str)> {
    if old == new {
        return None;
    }
    let prefix = old
        .chars()
        .zip(new.chars())
        .take_while(|(old, new)| old == new)
        .map(|(ch, _)| ch.len_utf8())
        .sum::<usize>();
    let suffix = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(old, new)| old == new)
        .map(|(ch, _)| ch.len_utf8())
        .sum::<usize>();
    Some((prefix..old.len() - suffix, &new[prefix..new.len() - suffix]))
}

pub(super) fn merge_edit(base: &str, source: &str, preview: String) -> String {
    let Some((source_change, new_source_text)) = difference(base, source) else {
        return preview;
    };
    let Some((preview_change, new_preview_text)) = difference(base, &preview) else {
        return source.to_owned();
    };
    let change_end = source_change.start + new_source_text.len();
    let translate = |at: usize, is_end| {
        if at <= source_change.start {
            at
        } else if at >= source_change.end {
            change_end + (at - source_change.end)
        } else if is_end {
            change_end
        } else {
            source_change.start
        }
    };
    let start = translate(preview_change.start, false);
    let end = translate(preview_change.end, true);
    let mut source = source.to_owned();
    source.replace_range(start..end, new_preview_text);
    source
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_split_changes_keep_utf8_boundaries() {
        assert_eq!(
            merge_edit("你和我", "你和我😀", "佳和我".into()),
            "佳和我😀"
        );
        assert_eq!(difference("你", "佳"), Some((0..3, "佳")));
    }
}
