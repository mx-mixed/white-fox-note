use super::{
    markdown_tools::{byte_offset, count},
    rtf,
};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use std::{fmt::Write, ops::Range};
use windows::Win32::UI::Controls::RichEdit::CHARRANGE;

pub(super) struct Rendered {
    pub content: String,
    pub projection: Projection,
}

pub(super) struct Projection {
    pub source: String,
    pub text: String,
    spans: Vec<Span>,
    groups: Vec<Span>,
}

struct Span {
    source: Range<usize>,
    visible: Range<usize>,
    code: bool,
}

impl Span {
    fn exact(&self, projection: &Projection) -> bool {
        projection.source[self.source.clone()] == projection.text[self.visible.clone()]
    }

    fn source_at(&self, visible: usize, projection: &Projection) -> usize {
        if self.exact(projection) {
            self.source.start + (visible - self.visible.start)
        } else if visible == self.visible.start {
            self.source.start
        } else {
            self.source.end
        }
    }

    fn visible_at(&self, source: usize, projection: &Projection) -> usize {
        if self.exact(projection) {
            self.visible.start + (source - self.source.start)
        } else if source == self.source.start {
            self.visible.start
        } else {
            self.visible.end
        }
    }
}

impl Projection {
    fn span_at(&self, at: usize, prefer_next: bool) -> Option<&Span> {
        self.spans
            .iter()
            .find(|span| {
                if prefer_next {
                    span.visible.start <= at && at < span.visible.end
                } else {
                    span.visible.start < at && at <= span.visible.end
                }
            })
            .or_else(|| {
                if at == 0 {
                    self.spans.first()
                } else {
                    self.spans.last()
                }
            })
    }

    pub fn source_selection(&self, selection: CHARRANGE) -> CHARRANGE {
        let start = byte_offset(&self.text, selection.cpMin);
        let end = byte_offset(&self.text, selection.cpMax);
        let source_at = |visible, prefer_next| {
            self.span_at(visible, prefer_next)
                .map_or(self.source.len(), |span| span.source_at(visible, self))
        };
        let first = source_at(start, start != end);
        let last = if start == end {
            first
        } else {
            source_at(end, false).max(first)
        };
        CHARRANGE {
            cpMin: count(&self.source[..first]),
            cpMax: count(&self.source[..last]),
        }
    }

    pub fn visible_selection(&self, source: CHARRANGE) -> CHARRANGE {
        let visible_at = |offset| {
            let byte = byte_offset(&self.source, offset);
            let visible = self
                .spans
                .iter()
                .find(|span| span.source.end >= byte)
                .map_or(self.text.len(), |span| {
                    span.visible_at(byte.max(span.source.start), self)
                });
            count(&self.text[..visible])
        };
        CHARRANGE {
            cpMin: visible_at(source.cpMin),
            cpMax: visible_at(source.cpMax),
        }
    }

    pub fn apply_edit(&self, text: &str, preserve_whitespace: bool) -> String {
        let Some((removed, inserted)) = difference(&self.text, text) else {
            return self.source.clone();
        };
        if removed.is_empty() {
            let span = self.span_at(removed.start, false);
            let position = span.map_or(self.source.len(), |span| {
                span.source_at(removed.start, self)
            });
            let mut source = self.source.clone();
            if self.spans.is_empty() && !source.trim().is_empty() {
                source.push_str("\n\n");
                source.push_str(&typed_text(inserted, false, preserve_whitespace));
            } else {
                source.insert_str(
                    position,
                    &typed_text(
                        inserted,
                        span.is_some_and(|span| span.code),
                        preserve_whitespace,
                    ),
                );
            }
            return source;
        }

        let contains = |outer: &Range<usize>, inner: &Range<usize>| {
            outer.start <= inner.start && inner.end <= outer.end
        };
        let mut patches = Vec::new();
        for group in self.groups.iter().rev() {
            if contains(&removed, &group.visible)
                && (inserted.is_empty() || group.visible != removed)
                && !patches
                    .iter()
                    .any(|(span, _, _): &(Range<usize>, _, _)| contains(span, &group.source))
            {
                patches.push((group.source.clone(), String::new(), false));
            }
        }
        let mut leftovers = None;
        for span in &self.spans {
            let start = removed.start.max(span.visible.start);
            let end = removed.end.min(span.visible.end);
            if start >= end
                || patches
                    .iter()
                    .any(|(range, _, _)| contains(range, &span.source))
            {
                continue;
            }
            if span.exact(self) {
                patches.push((
                    span.source_at(start, self)..span.source_at(end, self),
                    String::new(),
                    span.code,
                ));
            } else {
                let prefix = &self.text[span.visible.start..start];
                let suffix = &self.text[end..span.visible.end];
                if start == removed.start && !prefix.is_empty() {
                    leftovers = Some(span.source.start);
                }
                patches.push((
                    span.source.clone(),
                    typed_text(&format!("{prefix}{suffix}"), span.code, preserve_whitespace),
                    span.code,
                ));
            }
        }
        patches.sort_by_key(|(range, _, _)| (range.start, range.end));
        if let Some((range, replacement, code)) = patches.first_mut() {
            let text = typed_text(inserted, *code, preserve_whitespace);
            if leftovers == Some(range.start) {
                let span = self.span_at(removed.start, false).unwrap();
                let prefix = typed_text(
                    &self.text[span.visible.start..removed.start],
                    span.code,
                    preserve_whitespace,
                );
                replacement.insert_str(prefix.len(), &text);
            } else {
                replacement.insert_str(0, &text);
            }
        }
        let mut source = self.source.clone();
        let mut end = source.len();
        for (range, replacement, _) in patches.into_iter().rev() {
            if range.end <= end {
                end = range.start;
                source.replace_range(range, &replacement);
            }
        }
        source
    }
}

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

fn typed_text(text: &str, code: bool, preserve_whitespace: bool) -> String {
    if code {
        return text.to_owned();
    }
    let mut result = String::new();
    for ch in text.chars() {
        match ch {
            ' ' if preserve_whitespace => result.push_str("&#32;"),
            '\t' if preserve_whitespace => result.push_str("&#9;"),
            '\n' if preserve_whitespace => result.push_str("\\\n"),
            '\n' => result.push_str("\n\n"),
            '\\' | '*' | '_' | '`' | '[' | ']' | '~' | '<' | '>' | '&' | '|' | '#' | '!' | '-'
            | '+' | '=' | '.' | ')' => {
                result.push('\\');
                result.push(ch);
            }
            _ => result.push(ch),
        }
    }
    result
}

struct Builder<'a> {
    source: &'a str,
    rtf: String,
    text: String,
    spans: Vec<Span>,
    groups: Vec<Span>,
    group_starts: Vec<usize>,
}

impl Builder<'_> {
    fn record(&mut self, text: &str, source: Range<usize>, code: bool) {
        if !text.is_empty() {
            let start = self.text.len();
            self.text.push_str(text);
            self.spans.push(Span {
                source,
                visible: start..self.text.len(),
                code,
            });
        }
    }

    fn write(&mut self, text: &str, source: Range<usize>, code: bool) {
        rtf::write_text(&mut self.rtf, text);
        self.record(text, source, code);
    }

    fn paragraph(&mut self, block: Range<usize>) {
        if self.text.is_empty() || self.text.ends_with('\n') {
            return;
        }
        let start = block.start
            + self.source[block.clone()]
                .trim_end_matches(['\n', '\r'])
                .len();
        let end = start
            + self.source[start..]
                .chars()
                .take_while(|ch| matches!(ch, '\r' | '\n'))
                .count();
        self.rtf.push_str(r"\par ");
        self.record("\n", start..end, false);
    }

    fn paragraph_spaces(&mut self, block: &Range<usize>) {
        let content = self.source[block.clone()].trim_end_matches(['\n', '\r']);
        let end = block.start + content.len();
        let spaces = block.start + content.trim_end_matches([' ', '\t']).len();
        let start = self
            .spans
            .last()
            .map_or(spaces, |span| spaces.max(span.source.end));
        if start < end {
            self.write(&self.source[start..end], start..end, false);
        }
    }

    fn end_group(&mut self, source: Range<usize>) {
        let start = self.group_starts.pop().unwrap_or(self.text.len());
        let end = if self.text.ends_with('\n') {
            self.text.len() - 1
        } else {
            self.text.len()
        };
        if start < end {
            let stop = source.start
                + self.source[source.clone()]
                    .trim_end_matches(['\r', '\n'])
                    .len();
            self.groups.push(Span {
                source: source.start..stop,
                visible: start..end,
                code: false,
            });
        }
    }

    fn trim_final_code_break(&mut self) {
        if self.rtf.ends_with(r"\line ") {
            self.rtf.truncate(self.rtf.len() - r"\line ".len());
            self.text.pop();
            if let Some(span) = self.spans.last_mut() {
                span.visible.end -= 1;
                if self.source[span.source.clone()].ends_with('\n') {
                    span.source.end -= 1;
                }
                if span.visible.is_empty() {
                    self.spans.pop();
                }
            }
        }
    }

    fn finish(mut self) -> (String, String, Vec<Span>, Vec<Span>) {
        if self.rtf.ends_with(r"\par ") {
            self.rtf.truncate(self.rtf.len() - 5);
            self.text.pop();
            self.spans.pop();
        }
        // Markdown ignores trailing blank lines. Retain the blank paragraphs
        // entered in the formatted editor so the caret can keep typing there.
        let tail = self.source.trim_end_matches('\n').len();
        for start in (tail..self.source.len().saturating_sub(1)).step_by(2) {
            self.rtf.push_str(r"\par ");
            self.record("\n", start..start + 2, false);
        }
        (rtf::document(&self.rtf), self.text, self.spans, self.groups)
    }
}

fn starts_group(tag: &Tag<'_>) -> bool {
    matches!(
        tag,
        Tag::Strong
            | Tag::Emphasis
            | Tag::Strikethrough
            | Tag::Link { .. }
            | Tag::Heading { .. }
            | Tag::Item
            | Tag::CodeBlock(_)
    )
}

fn ends_group(tag: TagEnd) -> bool {
    matches!(
        tag,
        TagEnd::Strong
            | TagEnd::Emphasis
            | TagEnd::Strikethrough
            | TagEnd::Link
            | TagEnd::Heading(_)
            | TagEnd::Item
            | TagEnd::CodeBlock
    )
}

pub(super) fn render(source: impl Into<String>) -> Rendered {
    let source = source.into();
    let mut builder = Builder {
        source: &source,
        rtf: String::new(),
        text: String::new(),
        spans: Vec::new(),
        groups: Vec::new(),
        group_starts: Vec::new(),
    };
    let parser = Parser::new_ext(
        &source,
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS,
    );
    let mut lists = Vec::new();
    let mut picture = None;
    let mut linked = false;
    let mut code = false;
    for (event, range) in parser.into_offset_iter() {
        if let Some(id) = picture.as_deref() {
            if matches!(event, Event::End(TagEnd::Image)) {
                rtf::Picture { id, width: 100 }.reference(&mut builder.rtf);
                builder.record("\u{fffc}", range, false);
                picture = None;
            }
            continue;
        }
        if matches!(&event, Event::Start(tag) if starts_group(tag)) {
            builder.group_starts.push(builder.text.len());
        }
        if matches!(event, Event::End(TagEnd::CodeBlock)) {
            builder.trim_final_code_break();
        }
        if matches!(&event, Event::End(tag) if ends_group(*tag)) {
            builder.end_group(range.clone());
        }
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                let size = match level {
                    HeadingLevel::H1 => 34,
                    HeadingLevel::H2 => 28,
                    _ => 24,
                };
                let _ = write!(builder.rtf, r"{{\b\fs{size} ");
            }
            Event::Start(Tag::CodeBlock(_)) => {
                builder.rtf.push_str(r"{\f1 ");
                code = true;
            }
            Event::Start(Tag::Strong) => builder.rtf.push_str(r"{\b "),
            Event::Start(Tag::Emphasis) => builder.rtf.push_str(r"{\i "),
            Event::Start(Tag::Strikethrough) => builder.rtf.push_str(r"{\strike "),
            Event::Start(Tag::Link { dest_url, .. }) => {
                let target = if rtf::file_attachment(&dest_url).is_some() {
                    Some(dest_url.into_string())
                } else {
                    rtf::web_address(&dest_url).map(|url| url.to_string())
                };
                if let Some(target) = target {
                    rtf::start_link(&mut builder.rtf, &target);
                    linked = true;
                }
            }
            Event::Start(Tag::List(index)) => lists.push(index),
            Event::Start(Tag::Item) => {
                let start = range.start;
                let tail = &source[range];
                let length = tail
                    .find([' ', '\t', '\r', '\n'])
                    .map_or(0, |position| position + 1);
                let marker = if let Some(Some(index)) = lists.last_mut() {
                    let marker = format!("{index}. ");
                    *index = index.saturating_add(1);
                    marker
                } else {
                    String::from("• ")
                };
                builder.write(&marker, start..start + length, false);
            }
            Event::Start(Tag::Image { dest_url, .. }) => {
                picture = dest_url
                    .strip_prefix("note-image:")
                    .filter(|id| rtf::asset_id(id))
                    .map(str::to_owned);
            }
            Event::End(TagEnd::Heading(_) | TagEnd::CodeBlock) => {
                code = false;
                builder.rtf.push('}');
                builder.paragraph(range);
            }
            Event::End(TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough) => {
                builder.rtf.push('}')
            }
            Event::End(TagEnd::Link) => {
                if linked {
                    builder.rtf.push_str("}}");
                    linked = false;
                }
            }
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::End(TagEnd::Paragraph) => {
                builder.paragraph_spaces(&range);
                builder.paragraph(range);
            }
            Event::End(TagEnd::Item | TagEnd::TableHead | TagEnd::TableRow) => {
                builder.paragraph(range)
            }
            Event::End(TagEnd::TableCell) => builder.write("\t", range.end..range.end, false),
            Event::Code(text) => {
                let syntax = &source[range.clone()];
                let opening = syntax.bytes().take_while(|ch| *ch == b'`').count();
                let interior = &syntax[opening..syntax.len() - opening];
                let range = interior.find(text.as_ref()).map_or(range.clone(), |start| {
                    range.start + opening + start..range.start + opening + start + text.len()
                });
                builder.rtf.push_str(r"{\f1 ");
                builder.write(&text, range, true);
                builder.rtf.push('}');
            }
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                let start = range.start;
                let escapes = source[..start]
                    .bytes()
                    .rev()
                    .take_while(|ch| *ch == b'\\')
                    .count();
                let range = if escapes % 2 != 0
                    && text
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_punctuation)
                {
                    start - 1..range.end
                } else {
                    range
                };
                builder.write(&text, range, code);
            }
            Event::SoftBreak => builder.write(" ", range, false),
            Event::HardBreak => builder.write("\n", range, false),
            Event::Rule => {
                builder.write("────────", range.clone(), false);
                builder.paragraph(range);
            }
            Event::TaskListMarker(checked) => {
                builder.write(if checked { "☑ " } else { "☐ " }, range, false)
            }
            _ => {}
        }
    }
    let (content, text, spans, groups) = builder.finish();
    Rendered {
        content,
        projection: Projection {
            source,
            text,
            spans,
            groups,
        },
    }
}
