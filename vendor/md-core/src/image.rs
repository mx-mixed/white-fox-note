// Copyright © 2026 Don-Moahskarton
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0
/// Split a pandoc-style size suffix (` =WxH`, ` =Wx`, ` =xH`) off a raw
/// link-destination part. Returns the bare URL and the explicit size
/// (0.0 for a missing side).
pub fn split_size_suffix(raw: &str) -> (&str, Option<(f32, f32)>) {
    let t = raw.trim_start();
    if let Some(p) = t.find(" =") {
        let (url, rest) = t.split_at(p);
        let spec = rest.trim_start().strip_prefix('=').unwrap_or("").trim();
        if !spec.is_empty() {
            let lower = spec.to_ascii_lowercase();
            if let Some(x) = lower.find('x') {
                let w = lower[..x].trim().parse::<f32>().ok().filter(|v| *v > 0.0);
                let h = lower[x + 1..].trim().parse::<f32>().ok().filter(|v| *v > 0.0);
                if w.is_some() || h.is_some() {
                    return (url.trim_end(), Some((w.unwrap_or(0.0), h.unwrap_or(0.0))));
                }
            }
        }
    }
    (t, None)
}

/// Box size for an image with an optional explicit size (from a `=WxH`
/// suffix or `<img width height>`), clamped to the layout maxima.
pub fn image_box_size_sized(size: (u32, u32), explicit: Option<(f32, f32)>, max_w: f32, max_h: f32) -> (f32, f32) {
    if let Some((ew, eh)) = explicit {
        if ew > 0.0 && eh > 0.0 {
            // explicit size: honored exactly — shrunk only when it exceeds
            // the layout bounds, never enlarged (the raised max_h in the
            // layout is what lets a resize drag grow past the old 6-line cap)
            let scale = (max_w / ew).min(max_h / eh).min(1.0);
            return (ew * scale, eh * scale);
        }
        let natural = Some(size);
        if let Some((nw, nh)) = natural {
            if ew > 0.0 {
                let s = (max_w / ew).min(1.0);
                return (ew * s, nh as f32 * (ew / nw as f32) * s);
            }
            let s = (max_h / eh).min(1.0);
            return (nw as f32 * (eh / nh as f32) * s, eh * s);
        }
        if ew > 0.0 {
            return (max_w.min(ew), (max_h * 0.6).max(60.0));
        }
        return ((max_w * 0.4).max(80.0), max_h.min(eh));
    }
    let w = size.0 as f32;
    let h = size.1 as f32;
    let scale = (max_w / w).min(max_h / h).min(1.);
    (w * scale, h * scale)
}

/// The `alt` attribute of an `<img ...>` tag, if present.
pub fn img_tag_alt(tag: &str) -> Option<String> {
    let t = tag.trim().trim_start_matches('<').trim_start();
    if !t.to_ascii_lowercase().starts_with("img") {
        return None;
    }
    let b = t.as_bytes();
    let mut i = 3;
    while i < b.len() {
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        let ns = i;
        while i < b.len() && b[i] != b'=' && !(b[i] as char).is_whitespace() && b[i] != b'>' {
            i += 1;
        }
        if i == ns {
            break;
        }
        let name = t[ns..i].to_ascii_lowercase();
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        if b.get(i) == Some(&b'=') {
            i += 1;
            while i < b.len() && (b[i] as char).is_whitespace() {
                i += 1;
            }
            let q = b.get(i).copied();
            let (val, next) = if q == Some(b'"') || q == Some(b'\'') {
                let qq = q.unwrap();
                let vs = i + 1;
                let mut ve = vs;
                while ve < b.len() && b[ve] != qq {
                    ve += 1;
                }
                (t[vs..ve].to_string(), ve + 1)
            } else {
                let vs = i;
                let mut ve = vs;
                while ve < b.len() && !(b[ve] as char).is_whitespace() && b[ve] != b'>' {
                    ve += 1;
                }
                (t[vs..ve].to_string(), ve)
            };
            if name == "alt" {
                return Some(val);
            }
            i = next;
        }
    }
    None
}

/// Parse an `<img ...>` tag: returns (src, width, height) when it has a src.
pub fn parse_img_tag(tag: &str) -> Option<(String, Option<f32>, Option<f32>)> {
    let t = tag.trim().trim_start_matches('<').trim_start();
    if !t.to_ascii_lowercase().starts_with("img") {
        return None;
    }
    let b = t.as_bytes();
    let mut i = 3; // past "img"
    let mut src: Option<String> = None;
    let mut w: Option<f32> = None;
    let mut h: Option<f32> = None;
    while i < b.len() {
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        let ns = i;
        while i < b.len() && b[i] != b'=' && !(b[i] as char).is_whitespace() && b[i] != b'>' {
            i += 1;
        }
        if i == ns {
            break;
        }
        let name = t[ns..i].to_ascii_lowercase();
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        if b.get(i) == Some(&b'=') {
            i += 1;
            while i < b.len() && (b[i] as char).is_whitespace() {
                i += 1;
            }
            let q = b.get(i).copied();
            let (val, next) = if q == Some(b'"') || q == Some(b'\'') {
                let qq = q.unwrap();
                let vs = i + 1;
                let mut ve = vs;
                while ve < b.len() && b[ve] != qq {
                    ve += 1;
                }
                (t[vs..ve].to_string(), ve + 1)
            } else {
                let vs = i;
                let mut ve = vs;
                while ve < b.len() && !(b[ve] as char).is_whitespace() && b[ve] != b'>' {
                    ve += 1;
                }
                (t[vs..ve].to_string(), ve)
            };
            match name.as_str() {
                "src" => src = Some(val),
                "width" => w = val.trim_end_matches("px").trim().parse::<f32>().ok(),
                "height" => h = val.trim_end_matches("px").trim().parse::<f32>().ok(),
                _ => {}
            }
            i = next;
        }
    }
    src.map(|s| (s, w, h))
}

