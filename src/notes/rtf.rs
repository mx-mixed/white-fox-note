use html5ever::tokenizer::{BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use std::{cell::RefCell, fmt::Write, io};

const HEADER: &str = r"{\rtf1\ansi\deff0\uc1{\fonttbl{\f0\fnil Microsoft YaHei UI;}{\f1\fmodern Consolas;}}\f0\fs20 ";
const IMAGE: &str = r"{\*\whitefoximage ";
const PICTURE: &str = r"{\pict";
const DESCRIPTION: &str = r"{\sn wzDescription}{\sv whitefox-";

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Picture<'a> {
    pub id: &'a str,
    pub width: u8,
}

impl<'a> Picture<'a> {
    pub fn new(id: &'a str, width: u8) -> Option<Self> {
        asset_id(id).then_some(Self {
            id,
            width: width.clamp(15, 100),
        })
    }

    fn reference(&self, out: &mut String) {
        let _ = write!(out, "{IMAGE}{} {}}}", self.id, self.width);
    }

    pub fn description(&self) -> String {
        format!("whitefox-{}-{}", self.id, self.width)
    }
}

pub(super) fn asset_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

pub(super) fn document(body: &str) -> String {
    format!("{HEADER}{body}}}")
}

fn write_text(out: &mut String, text: &str) {
    for unit in text.encode_utf16() {
        match unit {
            10 => out.push_str(r"\line "),
            13 => {}
            9 => out.push_str(r"\tab "),
            32..=126 => {
                if matches!(unit as u8, b'\\' | b'{' | b'}') {
                    out.push('\\');
                }
                out.push(unit as u8 as char);
            }
            _ => {
                let _ = write!(out, r"\u{}?", unit as i16);
            }
        }
    }
}

pub(super) fn web_address(value: &str) -> Option<url::Url> {
    let address = url::Url::parse(value.trim()).ok()?;
    (matches!(address.scheme(), "http" | "https")
        && !address.as_str().contains(['"', '\\', '<', '>']))
    .then_some(address)
}

pub(super) fn file_attachment(target: &str) -> Option<&str> {
    let id = target.strip_prefix("note-file:")?;
    (id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(id)
}

fn start_link(out: &mut String, target: &str) {
    out.push_str(r#"{\field{\*\fldinst HYPERLINK ""#);
    write_text(out, target);
    out.push_str(r#""}{\fldrslt "#);
}

pub(super) fn hyperlink(label: &str, target: &str) -> String {
    let mut out = String::new();
    start_link(&mut out, target);
    write_text(&mut out, label);
    out.push_str("}}");
    document(&out)
}

fn in_picture(group: &str) -> Option<Picture<'_>> {
    let text = group.split_once(DESCRIPTION)?.1.split_once('}')?.0;
    let (id, width) = text.rsplit_once('-')?;
    Picture::new(id, width.parse().ok()?)
}

pub(super) fn selected_picture(text: &str) -> Option<Picture<'_>> {
    let group = text.split_once(PICTURE)?.1;
    in_picture(group)
}

pub(super) fn compact(text: &str) -> io::Result<String> {
    rewrite_groups(text, PICTURE, |group, out| {
        let image = in_picture(group).ok_or_else(|| io::Error::other("记事图片缺少原件引用"))?;
        image.reference(out);
        Ok(())
    })
}

pub(super) fn inflate(
    text: &str,
    mut embed: impl FnMut(Picture<'_>) -> io::Result<String>,
) -> io::Result<String> {
    rewrite_groups(text, IMAGE, |group, out| {
        let body = &group[IMAGE.len()..group.len() - 1];
        let (id, width) = body
            .rsplit_once(' ')
            .ok_or_else(|| io::Error::other("记事图片引用无效"))?;
        let picture = Picture::new(id, width.parse().unwrap_or(100))
            .ok_or_else(|| io::Error::other("记事图片引用无效"))?;
        out.push_str(&embed(picture)?);
        Ok(())
    })
}

fn rewrite_groups(
    text: &str,
    prefix: &str,
    mut replace: impl FnMut(&str, &mut String) -> io::Result<()>,
) -> io::Result<String> {
    if !text.contains(prefix) {
        return Ok(text.into());
    }
    let mut output = String::new();
    let mut index = 0;
    let mut last = 0;
    let bytes = text.as_bytes();
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += 2;
        } else if bytes[index] == b'{' && bytes[index..].starts_with(prefix.as_bytes()) {
            let mut end = index + 1;
            let mut depth = 1;
            while end < bytes.len() && depth > 0 {
                match bytes[end] {
                    b'\\' => end += 1,
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                end += 1;
            }
            if depth != 0 {
                return Err(io::Error::other("记事图片块不完整"));
            }
            output.push_str(&text[last..index]);
            replace(&text[index..end], &mut output)?;
            last = end;
            index = end;
        } else {
            index += 1;
        }
    }
    output.push_str(&text[last..]);
    Ok(output)
}

pub(super) fn markdown(source: &str) -> String {
    let parser = Parser::new_ext(
        source,
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS,
    );
    let mut out = String::new();
    let mut list = Vec::new();
    let mut inline_image: Option<String> = None;
    let mut linked = false;
    for event in parser {
        if let Some(ref id) = inline_image {
            if matches!(event, Event::End(TagEnd::Image)) {
                Picture { id, width: 100 }.reference(&mut out);
                inline_image = None;
            }
            continue;
        }
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                let size = match level {
                    HeadingLevel::H1 => 34,
                    HeadingLevel::H2 => 28,
                    _ => 24,
                };
                let _ = write!(out, r"{{\b\fs{size} ");
            }
            Event::Start(Tag::CodeBlock(_)) => out.push_str(r"{\f1 "),
            Event::Start(Tag::Strong) => out.push_str(r"{\b "),
            Event::Start(Tag::Emphasis) => out.push_str(r"{\i "),
            Event::Start(Tag::Strikethrough) => out.push_str(r"{\strike "),
            Event::Start(Tag::Link { dest_url, .. }) => {
                if file_attachment(&dest_url).is_some() {
                    start_link(&mut out, &dest_url);
                    linked = true;
                } else if let Some(address) = web_address(&dest_url) {
                    start_link(&mut out, address.as_str());
                    linked = true;
                }
            }
            Event::Start(Tag::List(index)) => list.push(index),
            Event::Start(Tag::Item) => {
                if let Some(Some(index)) = list.last_mut() {
                    let _ = write!(out, "{index}. ");
                    *index = index.saturating_add(1);
                } else {
                    write_text(&mut out, "• ");
                }
            }
            Event::Start(Tag::Image { dest_url, .. }) => {
                if let Some(id) = dest_url
                    .strip_prefix("note-image:")
                    .filter(|id| asset_id(id))
                {
                    inline_image = Some(id.to_owned());
                }
            }
            Event::End(TagEnd::Heading(_) | TagEnd::CodeBlock) => out.push_str(r"}\par "),
            Event::End(TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough) => out.push('}'),
            Event::End(TagEnd::Link) => {
                if linked {
                    out.push_str("}}");
                    linked = false;
                }
            }
            Event::End(TagEnd::List(_)) => {
                list.pop();
            }
            Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::TableHead | TagEnd::TableRow) => {
                paragraph(&mut out)
            }
            Event::End(TagEnd::TableCell) => out.push_str(r"\tab "),
            Event::Code(text) => {
                out.push_str(r"{\f1 ");
                write_text(&mut out, &text);
                out.push('}');
            }
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                write_text(&mut out, &text)
            }
            Event::SoftBreak => out.push(' '),
            Event::HardBreak => out.push_str(r"\line "),
            Event::Rule => {
                write_text(&mut out, "────────");
                paragraph(&mut out);
            }
            Event::TaskListMarker(checked) => {
                write_text(&mut out, if checked { "☑ " } else { "☐ " })
            }
            _ => {}
        }
    }
    document(&out)
}

fn paragraph(out: &mut String) {
    if !out.is_empty() && !out.ends_with(r"\par ") {
        out.push_str(r"\par ");
    }
}

#[derive(Default)]
struct LegacyBody {
    output: String,
    list: Vec<Option<usize>>,
    skipped: usize,
}

struct LegacyHtml(RefCell<LegacyBody>);

impl TokenSink for LegacyHtml {
    type Handle = ();

    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        let mut body = self.0.borrow_mut();
        match token {
            Token::TagToken(tag) => {
                let name: &str = tag.name.as_ref();
                let start = tag.kind == TagKind::StartTag;
                if matches!(name, "script" | "style" | "iframe") {
                    body.skipped = if start {
                        body.skipped + 1
                    } else {
                        body.skipped.saturating_sub(1)
                    };
                } else if body.skipped == 0 {
                    body.tag(name, start, &tag);
                }
            }
            Token::CharacterTokens(text) if body.skipped == 0 => {
                write_text(&mut body.output, &text)
            }
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

impl LegacyBody {
    fn tag(&mut self, name: &str, start: bool, tag: &html5ever::tokenizer::Tag) {
        let style = match name {
            "b" | "strong" => r"{\b ",
            "i" | "em" => r"{\i ",
            "s" | "strike" | "del" => r"{\strike ",
            "u" => r"{\ul ",
            _ => "",
        };
        if !style.is_empty() {
            self.output.push_str(if start { style } else { "}" });
            return;
        }
        match (start, name) {
            (_, "div" | "p" | "blockquote") | (false, "li") => paragraph(&mut self.output),
            (true, "br") => self.output.push_str(r"\line "),
            (true, "ul" | "ol") => {
                paragraph(&mut self.output);
                self.list.push((name == "ol").then_some(1));
            }
            (false, "ul" | "ol") => {
                self.list.pop();
            }
            (true, "li") => {
                if let Some(Some(index)) = self.list.last_mut() {
                    let _ = write!(self.output, "{index}. ");
                    *index += 1;
                } else {
                    // A Rich Edit paragraph bullet stays editable after migration.
                    self.output.push_str(r"{\*\pn\pnlvlblt{\pntxtb\u8226?}} ");
                }
            }
            (true, "img") => {
                let attribute = |name: &str| -> Option<&str> {
                    tag.attrs
                        .iter()
                        .find(|attr| &*attr.name.local == name)
                        .map(|attr| attr.value.as_ref())
                };
                if let Some(image) = attribute("data-asset").and_then(|id| {
                    Picture::new(
                        id,
                        attribute("data-width")
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(100),
                    )
                }) {
                    image.reference(&mut self.output);
                }
            }
            _ => {}
        }
    }
}

pub(super) fn legacy(source: &str) -> String {
    let input = BufferQueue::default();
    input.push_back(source.into());
    let tokenizer = Tokenizer::new(
        LegacyHtml(RefCell::new(LegacyBody::default())),
        Default::default(),
    );
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    document(&tokenizer.sink.0.into_inner().output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_markdown_and_uses_only_local_images() {
        let result = markdown(
            "**粗体** ~~gone~~\n\n![a](note-image:abc) ![external](https://example.com/image)\n\n[link](javascript:alert)",
        );
        assert!(
            result.contains(r"{\b \u31895?\u20307?}") && result.contains(r"{\strike gone}"),
            "{result}"
        );
        assert!(result.contains(r"{\*\whitefoximage abc 100}"));
        assert!(
            result.contains("external")
                && !result.contains("https:")
                && !result.contains("javascript:")
        );
    }

    #[test]
    fn migrates_browser_markup_and_preserves_the_picture_reference() {
        let result = legacy(
            r#"开<b>始 &amp; \</b><div><i>行</i><img data-asset="img-123" data-width="35"><script>ignored</script></div>"#,
        );
        assert!(result.contains(r"{\b \u22987? & \\}"), "{result}");
        assert!(!result.contains("ignored") && result.contains(r"{\*\whitefoximage img-123 35}"));
        let rendered = inflate(&result, |picture| Ok(picture.description())).unwrap();
        assert!(rendered.contains("whitefox-img-123-35"));
    }
}
