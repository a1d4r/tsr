//! What the answers of S3 take of XML: the texts of elements without attributes, by their names.

/// The insides of all elements of this name, one after another.
pub fn elements<'a>(xml: &'a str, name: &str) -> impl Iterator<Item = &'a str> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let mut rest = xml;
    std::iter::from_fn(move || {
        let (_, inside) = rest.split_once(&open)?;
        let (inside, after) = inside.split_once(&close)?;
        rest = after;
        Some(inside)
    })
}

/// The text of the first element of this name.
pub fn text(xml: &str, name: &str) -> Option<String> {
    let mut rest = elements(xml, name).next()?;
    let mut out = String::with_capacity(rest.len());
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        let (entity, after) = after.split_once(';')?;
        out.push(match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let number = entity.strip_prefix('#')?;
                let number = match number.strip_prefix('x') {
                    Some(hex) => u32::from_str_radix(hex, 16),
                    None => number.parse(),
                };
                char::from_u32(number.ok()?)?
            }
        });
        rest = after;
    }
    out.push_str(rest);
    Some(out)
}

/// `text` as the inside of an element.
pub fn escape(text: &str) -> String {
    let text = text.replace('&', "&amp;").replace('<', "&lt;");
    text.replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elements_are_found_and_their_texts_read() {
        let xml = "<?xml version=\"1.0\"?><List xmlns=\"a\"><Part><PartNumber>1</PartNumber>\
                   <ETag>&#34;a&quot;</ETag></Part><Part><ETag>&#x3c;&lt;b</ETag></Part></List>";
        let tags: Vec<_> = elements(xml, "Part")
            .map(|part| text(part, "ETag"))
            .collect();
        assert_eq!(tags, [Some("\"a\"".to_string()), Some("<<b".to_string())]);
        assert_eq!(text(xml, "PartNumber").as_deref(), Some("1"));
        assert_eq!(
            text(&format!("<A>{}</A>", escape("<&\">")), "A").as_deref(),
            Some("<&\">")
        );
        for bad in [
            "",
            "<A>",
            "</A><A>",
            "<A>&</A>",
            "<A>&x;</A>",
            "<A>&#xd800;</A>",
            "<A>&#;</A>",
        ] {
            assert_eq!(text(bad, "A"), None, "{bad}");
        }
    }
}
