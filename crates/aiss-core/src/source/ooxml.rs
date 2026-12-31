use anyhow::Result;
use quick_xml::events::Event;
use quick_xml::reader::Reader;
use std::collections::HashMap;
use std::io::{Cursor, Read};

// one comment pulled out of a .docx's embedded comment store (word/comments.xml).
// office-editing-mode comments live here, not in the Drive comments API.
#[derive(Debug, Clone)]
pub struct DocxComment {
    pub id: String,
    pub author: Option<String>,
    pub date: Option<String>, // iso8601
    pub text: String,
    // w:id of the comment this one replies to (thread parent), if any
    pub parent_id: Option<String>,
    pub resolved: bool,
}

pub fn parse_docx_comments(bytes: &[u8]) -> Result<Vec<DocxComment>> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))?;
    let comments_xml = match read_entry(&mut zip, "word/comments.xml") {
        Some(s) => s,
        None => return Ok(Vec::new()), // no comments part → nothing to do
    };
    let extended = read_entry(&mut zip, "word/commentsExtended.xml").unwrap_or_default();

    let raw = parse_comments(&comments_xml)?;
    let ext = parse_extended(&extended);

    // map each comment's paragraph ids -> its w:id, so a reply's paraIdParent can
    // be resolved back to the parent comment
    let mut para_to_comment: HashMap<String, String> = HashMap::new();
    for c in &raw {
        for p in &c.para_ids {
            para_to_comment.insert(p.clone(), c.id.clone());
        }
    }

    let mut out = Vec::with_capacity(raw.len());
    for c in raw {
        let mut parent_id = None;
        let mut resolved = false;
        for p in &c.para_ids {
            if let Some((parent_para, done)) = ext.get(p) {
                resolved = resolved || *done;
                if parent_id.is_none() {
                    if let Some(pp) = parent_para {
                        parent_id = para_to_comment.get(pp).cloned();
                    }
                }
            }
        }
        out.push(DocxComment {
            id: c.id,
            author: c.author,
            date: c.date,
            text: c.text,
            parent_id,
            resolved,
        });
    }
    Ok(out)
}

fn read_entry(zip: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<String> {
    let mut f = zip.by_name(name).ok()?;
    let mut s = String::new();
    f.read_to_string(&mut s).ok()?;
    Some(s)
}

struct RawComment {
    id: String,
    author: Option<String>,
    date: Option<String>,
    text: String,
    para_ids: Vec<String>,
}

fn attr<'a>(e: &'a quick_xml::events::BytesStart, key: &[u8]) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.as_ref() == key)
        .and_then(|a| String::from_utf8(a.value.into_owned()).ok())
}

fn parse_comments(xml: &str) -> Result<Vec<RawComment>> {
    let mut reader = Reader::from_str(xml);
    let mut out = Vec::new();
    let mut cur: Option<RawComment> = None;
    let mut in_text = false;
    loop {
        match reader.read_event()? {
            Event::Start(e) if e.name().as_ref() == b"w:comment" => {
                cur = Some(RawComment {
                    id: attr(&e, b"w:id").unwrap_or_default(),
                    author: attr(&e, b"w:author"),
                    date: attr(&e, b"w:date"),
                    text: String::new(),
                    para_ids: Vec::new(),
                });
            }
            Event::End(e) if e.name().as_ref() == b"w:comment" => {
                if let Some(mut c) = cur.take() {
                    c.text = c.text.trim().to_string();
                    out.push(c);
                }
            }
            Event::Start(e) if e.name().as_ref() == b"w:p" => {
                if let (Some(c), Some(pid)) = (cur.as_mut(), attr(&e, b"w14:paraId")) {
                    c.para_ids.push(pid);
                    // separate paragraphs within a comment with a newline
                    if !c.text.is_empty() {
                        c.text.push('\n');
                    }
                }
            }
            Event::Start(e) if e.name().as_ref() == b"w:t" => in_text = true,
            Event::End(e) if e.name().as_ref() == b"w:t" => in_text = false,
            Event::Text(t) if in_text => {
                if let Some(c) = cur.as_mut() {
                    c.text.push_str(&t.xml_content().unwrap_or_default());
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

// paraId -> (paraIdParent, done) from word/commentsExtended.xml
fn parse_extended(xml: &str) -> HashMap<String, (Option<String>, bool)> {
    let mut map = HashMap::new();
    if xml.is_empty() {
        return map;
    }
    let mut reader = Reader::from_str(xml);
    loop {
        let ev = match reader.read_event() {
            Ok(ev) => ev,
            Err(_) => break,
        };
        match ev {
            Event::Empty(e) | Event::Start(e) if e.name().as_ref() == b"w15:commentEx" => {
                if let Some(para) = attr(&e, b"w15:paraId") {
                    let parent = attr(&e, b"w15:paraIdParent");
                    let done = attr(&e, b"w15:done")
                        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                        .unwrap_or(false);
                    map.insert(para, (parent, done));
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_comments_with_threads_and_resolved() {
        let comments = r#"<?xml version="1.0"?>
<w:comments xmlns:w="w" xmlns:w14="w14">
  <w:comment w:id="0" w:author="Alex Smith" w:date="2026-06-16T12:36:00Z">
    <w:p w14:paraId="AAAA"><w:r><w:t>this is wrong, there is no cache here</w:t></w:r></w:p>
  </w:comment>
  <w:comment w:id="1" w:author="Grace Jones" w:date="2026-06-16T15:22:00Z">
    <w:p w14:paraId="BBBB"><w:r><w:t>Removed</w:t></w:r></w:p>
  </w:comment>
</w:comments>"#;
        let extended = r#"<?xml version="1.0"?>
<w15:commentsEx xmlns:w15="w15">
  <w15:commentEx w15:paraId="AAAA" w15:done="0"/>
  <w15:commentEx w15:paraId="BBBB" w15:paraIdParent="AAAA" w15:done="1"/>
</w15:commentsEx>"#;
        // assemble a tiny docx (zip) in memory
        let buf = build_docx(comments, extended);
        let parsed = parse_docx_comments(&buf).unwrap();
        assert_eq!(parsed.len(), 2);
        let root = &parsed[0];
        assert_eq!(root.author.as_deref(), Some("Alex Smith"));
        assert!(root.text.contains("this is wrong"));
        assert!(root.parent_id.is_none());
        let reply = &parsed[1];
        assert_eq!(reply.parent_id.as_deref(), Some("0"));
        assert!(reply.resolved, "reply marked done=1");
    }

    fn build_docx(comments: &str, extended: &str) -> Vec<u8> {
        use std::io::Write;
        let mut cur = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut cur);
            let opts: zip::write::FileOptions<()> = zip::write::FileOptions::default();
            zw.start_file("word/comments.xml", opts).unwrap();
            zw.write_all(comments.as_bytes()).unwrap();
            zw.start_file("word/commentsExtended.xml", opts).unwrap();
            zw.write_all(extended.as_bytes()).unwrap();
            zw.finish().unwrap();
        }
        cur.into_inner()
    }
}
