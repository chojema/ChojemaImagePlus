//! Title and tags stored in a JPEG's XMP (dc:title, dc:subject). Only those two properties are
//! replaced; every other byte of the photo and its other metadata is carried over as it is.

use crate::transfer::{in_package, reason, Done, Failure, Outcome, Progress};
use quick_xml::escape::{escape, unescape};
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{Namespace, ResolveResult};
use quick_xml::reader::NsReader;
use serde::Deserialize;
use std::fs::{self, File, FileTimes};
use std::io::{Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXIF: &[u8] = b"Exif\0";
const MPF: &[u8] = b"MPF\0";
const PHOTOSHOP: &[u8] = b"Photoshop 3.0\0";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const DC: &str = "http://purl.org/dc/elements/1.1/";
const EMPTY: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"></rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>";
const UNSUPPORTED: &str = "metadata_unsupported";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Labels {
    pub title: String,
    pub tags: Vec<String>,
}

#[derive(Deserialize)]
pub struct Change {
    /// None keeps each photo's title; an empty title removes it.
    title: Option<String>,
    add: Vec<String>,
    remove: Vec<String>,
}

/// The XMP packets a change replaced, so undo restores exactly what was there.
pub struct Undo {
    path: PathBuf,
    old: Option<Vec<u8>>,
    new: Option<Vec<u8>>,
}

struct Segment {
    marker: u8,
    range: Range<usize>,
}

impl Segment {
    fn payload<'a>(&self, bytes: &'a [u8], id: &[u8]) -> Option<&'a [u8]> {
        bytes[self.range.start + 4..self.range.end].strip_prefix(id)
    }
}

/// The segments before the image data.
fn segments(bytes: &[u8]) -> Result<Vec<Segment>, String> {
    let bad = || "not_jpeg".to_string();
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return Err(bad());
    }
    let mut out = Vec::new();
    let mut at = 2;
    loop {
        if *bytes.get(at).ok_or_else(bad)? != 0xff {
            return Err(bad());
        }
        let marker = *bytes.get(at + 1).ok_or_else(bad)?;
        match marker {
            0xff => {
                at += 1;
                continue;
            }
            0xda => return Ok(out),
            0x00 | 0x01 | 0xd0..=0xd9 => return Err(bad()),
            _ => {}
        }
        let size = bytes.get(at + 2..at + 4).ok_or_else(bad)?;
        let end = at + 2 + u16::from_be_bytes([size[0], size[1]]) as usize;
        if end < at + 4 || end > bytes.len() {
            return Err(bad());
        }
        out.push(Segment { marker, range: at..end });
        at = end;
    }
}

fn is(segment: &Segment, bytes: &[u8], marker: u8, id: &[u8]) -> bool {
    segment.marker == marker && segment.payload(bytes, id).is_some()
}

fn packet<'a>(bytes: &'a [u8], list: &[Segment]) -> Option<&'a [u8]> {
    list.iter().filter(|s| s.marker == 0xe1).find_map(|s| s.payload(bytes, XMP))
}

/// Everything except the XMP packet and the MPF index, whose sizes depend on it.
fn untouched(bytes: &[u8]) -> Result<Vec<&[u8]>, String> {
    let mut parts = Vec::new();
    let mut at = 0;
    let mut skipped = false;
    for s in segments(bytes)? {
        let xmp = !skipped && is(&s, bytes, 0xe1, XMP);
        skipped |= xmp;
        if xmp || is(&s, bytes, 0xe2, MPF) {
            parts.push(&bytes[at..s.range.start]);
            at = s.range.end;
        }
    }
    parts.push(&bytes[at..]);
    Ok(parts)
}

/// Replaces, adds or (with None) removes the XMP packet.
fn with_packet(bytes: &[u8], packet: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let list = segments(bytes)?;
    let place = match list.iter().find(|s| is(s, bytes, 0xe1, XMP)) {
        Some(s) => s.range.clone(),
        None => {
            let at = list
                .iter()
                .take_while(|s| s.marker == 0xe0 || is(s, bytes, 0xe1, EXIF))
                .last()
                .map_or(2, |s| s.range.end);
            at..at
        }
    };
    let mut segment = Vec::new();
    if let Some(packet) = packet {
        let size = u16::try_from(packet.len() + XMP.len() + 2).map_err(|_| "metadata_too_large")?;
        segment.extend([0xff, 0xe1]);
        segment.extend(size.to_be_bytes());
        segment.extend(XMP);
        segment.extend(packet);
    }
    let mut out = Vec::with_capacity(bytes.len() + segment.len());
    out.extend(&bytes[..place.start]);
    out.extend(&segment);
    out.extend(&bytes[place.end..]);
    let grown = (segment.len() as u32).wrapping_sub(place.len() as u32);
    for s in segments(&out)?.iter().filter(|s| is(s, &out, 0xe2, MPF)).map(|s| s.range.clone()).collect::<Vec<_>>() {
        let base = s.start + 4 + MPF.len();
        shift_images(&mut out[base..s.end], grown, place.start > s.start);
    }
    if untouched(bytes)?.concat() != untouched(&out)?.concat() {
        return Err("failed".into());
    }
    Ok(out)
}

/// Files holding several images (HDR gain maps, previews) index them by size and offset. Keeps
/// that index right after the main image, which contains the XMP packet, changed size.
fn shift_images(tiff: &mut [u8], grown: u32, packet_follows: bool) -> Option<()> {
    let little = tiff.starts_with(b"II");
    let u32_at = |t: &[u8], at: usize| -> Option<u32> {
        let b: [u8; 4] = t.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    };
    let u16_at = |t: &[u8], at: usize| -> Option<u16> {
        let b: [u8; 2] = t.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    };
    let ifd = u32_at(tiff, 4)? as usize;
    let entry = (0..u16_at(tiff, ifd)? as usize)
        .map(|i| ifd + 2 + i * 12)
        .find(|&at| u16_at(tiff, at) == Some(0xb002))?;
    let (size, start) = (u32_at(tiff, entry + 4)? as usize, u32_at(tiff, entry + 8)? as usize);
    for at in (0..size / 16).map(|i| start + i * 16) {
        let offset = u32_at(tiff, at + 8)?;
        let field = if offset == 0 { at + 4 } else if packet_follows { at + 8 } else { continue };
        let value = u32_at(tiff, field)?.wrapping_add(grown);
        tiff.get_mut(field..field + 4)?
            .copy_from_slice(&if little { value.to_le_bytes() } else { value.to_be_bytes() });
    }
    Some(())
}

#[derive(Default)]
struct Properties {
    title: Option<(Range<usize>, String)>,
    tags: Option<(Range<usize>, Vec<String>)>,
    /// Where a new property block goes: just before `</rdf:RDF>`.
    end: Option<usize>,
    about: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Tag {
    Rdf,
    Description,
    Title,
    Tags,
    Item,
    Other,
}

fn properties(xml: &str) -> Result<Properties, String> {
    let bad = || UNSUPPORTED.to_string();
    let mut out = Properties::default();
    let mut reader = NsReader::from_str(xml);
    // Each open element with where it starts and where its content starts.
    let mut stack: Vec<(Tag, usize, usize)> = Vec::new();
    let mut items: Vec<(bool, String)> = Vec::new();
    let mut item: Option<(usize, bool)> = None;
    let mut described = false;
    loop {
        let before = reader.buffer_position() as usize;
        let (event, tag) = {
            let (ns, event) = reader.read_resolved_event().map_err(|_| bad())?;
            let tag = match &event {
                Event::Start(e) | Event::Empty(e) => {
                    let parent = stack.last().map(|(tag, ..)| *tag);
                    let inside = stack.iter().any(|(tag, ..)| matches!(tag, Tag::Title | Tag::Tags));
                    match (ns, e.local_name().as_ref()) {
                        (ResolveResult::Bound(Namespace(RDF)), "li") if inside => Tag::Item,
                        (ResolveResult::Bound(Namespace(RDF)), "Alt" | "Bag" | "Seq") => Tag::Other,
                        // A title or tag with qualifiers would lose them when rewritten.
                        _ if inside => return Err(bad()),
                        (ResolveResult::Bound(Namespace(RDF)), "RDF") => Tag::Rdf,
                        // Descriptions nested in another property describe something else.
                        (ResolveResult::Bound(Namespace(RDF)), "Description") if parent == Some(Tag::Rdf) => Tag::Description,
                        (ResolveResult::Bound(Namespace(DC)), "title") if parent == Some(Tag::Description) => Tag::Title,
                        (ResolveResult::Bound(Namespace(DC)), "subject") if parent == Some(Tag::Description) => Tag::Tags,
                        _ => Tag::Other,
                    }
                }
                _ => Tag::Other,
            };
            (event, tag)
        };
        let after = reader.buffer_position() as usize;
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::Eof if stack.is_empty() => return Ok(out),
            Event::Eof => return Err(bad()),
            Event::Start(e) | Event::Empty(e) => {
                match tag {
                    Tag::Description => {
                        let about = description(&reader, &e)?;
                        if !described {
                            out.about = about;
                            described = true;
                        }
                    }
                    Tag::Title | Tag::Tags => items.clear(),
                    Tag::Item => {
                        let default = e.attributes().flatten().any(|a| {
                            a.key.0 == "xml:lang" && a.value == "x-default"
                        });
                        if empty {
                            items.push((default, String::new()));
                        } else if item.replace((after, default)).is_some() {
                            return Err(bad());
                        }
                    }
                    _ => {}
                }
                if !empty {
                    stack.push((tag, before, after));
                } else if matches!(tag, Tag::Title | Tag::Tags) {
                    property(&mut out, tag, before..after, &mut items, xml)?;
                }
            }
            Event::End(_) => {
                let (tag, start, content) = stack.pop().ok_or_else(bad)?;
                match tag {
                    Tag::Rdf => out.end = Some(before),
                    Tag::Item => {
                        let (from, default) = item.take().ok_or_else(bad)?;
                        items.push((default, text(&xml[from..before])?));
                    }
                    Tag::Title | Tag::Tags => {
                        // A value written without a list.
                        let inner = &xml[content..before];
                        if items.is_empty() && !inner.contains('<') && !inner.trim().is_empty() {
                            items.push((true, text(inner)?));
                        }
                        property(&mut out, tag, start..after, &mut items, xml)?;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

fn text(raw: &str) -> Result<String, String> {
    if raw.contains('<') {
        return Err(UNSUPPORTED.into());
    }
    unescape(raw).map(|s| s.trim().to_string()).map_err(|_| UNSUPPORTED.into())
}

/// Checks a description's attributes and returns its rdf:about.
fn description(reader: &NsReader<&[u8]>, e: &BytesStart) -> Result<String, String> {
    let mut about = String::new();
    for a in e.attributes() {
        let a = a.map_err(|_| UNSUPPORTED)?;
        let (ns, local) = reader.resolver().resolve_attribute(a.key);
        let ResolveResult::Bound(Namespace(ns)) = ns else { continue };
        match local.as_ref() {
            "about" if ns == RDF => about = a.value.to_string(),
            "title" | "subject" if ns == DC => return Err(UNSUPPORTED.into()),
            _ => {}
        }
    }
    Ok(about)
}

fn property(out: &mut Properties, tag: Tag, range: Range<usize>, items: &mut Vec<(bool, String)>, xml: &str) -> Result<(), String> {
    let twice = if tag == Tag::Title { out.title.is_some() } else { out.tags.is_some() };
    if twice || !xml[range.clone()].starts_with('<') {
        return Err(UNSUPPORTED.into());
    }
    let items = std::mem::take(items);
    if tag == Tag::Title {
        let title = items.iter().find(|(default, _)| *default).or(items.first()).map(|(_, s)| s.clone());
        out.title = Some((range, title.unwrap_or_default()));
    } else {
        out.tags = Some((range, items.into_iter().map(|(_, s)| s).filter(|s| !s.is_empty()).collect()));
    }
    Ok(())
}

/// Title and keywords in the older IPTC block, used where the XMP has none.
fn iptc(bytes: &[u8], list: &[Segment]) -> Labels {
    let mut out = Labels::default();
    for block in list.iter().filter(|s| s.marker == 0xed).filter_map(|s| s.payload(bytes, PHOTOSHOP)) {
        let mut at = 0;
        while let Some(head) = block.get(at..at + 7).filter(|h| h.starts_with(b"8BIM")) {
            let start = at + 6 + (head[6] as usize + 2) / 2 * 2;
            let Some(size) = block.get(start..start + 4) else { break };
            let size = u32::from_be_bytes(size.try_into().unwrap()) as usize;
            let Some(mut data) = block.get(start + 4..).and_then(|d| d.get(..size)) else { break };
            at = start + 4 + size + size % 2;
            if head[4..6] != [0x04, 0x04] {
                continue;
            }
            while let [0x1c, record, set, a, b, rest @ ..] = data {
                let Some(value) = rest.get(..u16::from_be_bytes([*a, *b]) as usize) else { break };
                data = &rest[value.len()..];
                let value = match std::str::from_utf8(value) {
                    Ok(s) => s.trim().to_string(),
                    Err(_) => value.iter().map(|&b| b as char).collect::<String>().trim().to_string(),
                };
                match (record, set) {
                    (2, 5) => out.title = value,
                    (2, 25) if !value.is_empty() => out.tags.push(value),
                    _ => {}
                }
            }
        }
    }
    out
}

/// What the photo shows now, with its XMP text and parsed properties.
fn current(bytes: &[u8]) -> Result<(Labels, Labels, String, Properties), String> {
    let list = segments(bytes)?;
    let xml = match packet(bytes, &list) {
        Some(p) => std::str::from_utf8(p).map_err(|_| UNSUPPORTED)?.to_string(),
        None => EMPTY.to_string(),
    };
    let found = properties(&xml)?;
    let old = iptc(bytes, &list);
    let labels = Labels {
        title: found.title.as_ref().map_or(&old.title, |(_, s)| s).clone(),
        tags: found.tags.as_ref().map_or(&old.tags, |(_, s)| s).clone(),
    };
    Ok((labels, old, xml, found))
}

pub fn parse(bytes: &[u8]) -> Result<Labels, String> {
    current(bytes).map(|(labels, ..)| labels)
}

/// The photo with the given title and tags, or None when it already has them.
pub fn relabel(bytes: &[u8], wanted: &Labels) -> Result<Option<Vec<u8>>, String> {
    let (now, old, xml, found) = current(bytes)?;
    if now == *wanted {
        return Ok(None);
    }
    let end = found.end.ok_or(UNSUPPORTED)?;
    let list = |kind: &str, attribute: &str, items: &[String]| {
        let items: String = items.iter().map(|s| format!("<rdf:li{attribute}>{}</rdf:li>", escape(s.as_str()))).collect();
        format!("<rdf:{kind}>{items}</rdf:{kind}>")
    };
    let element = |name: &str, body: String| format!("<dc:{name} xmlns:dc=\"{DC}\" xmlns:rdf=\"{RDF}\">{body}</dc:{name}>");
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut added = String::new();
    let mut put = |range: Option<Range<usize>>, value: String| match range {
        Some(range) => edits.push((range, value)),
        None => added.push_str(&value),
    };
    // A removed value stays as an empty list if the IPTC block would otherwise bring it back.
    if now.title != wanted.title {
        let titles: &[String] = if wanted.title.is_empty() { &[] } else { std::slice::from_ref(&wanted.title) };
        let value = if titles.is_empty() && old.title.is_empty() { String::new() }
            else { element("title", list("Alt", " xml:lang=\"x-default\"", titles)) };
        put(found.title.map(|(range, _)| range), value);
    }
    if now.tags != wanted.tags {
        let value = if wanted.tags.is_empty() && old.tags.is_empty() { String::new() }
            else { element("subject", list("Bag", "", &wanted.tags)) };
        put(found.tags.map(|(range, _)| range), value);
    }
    if !added.is_empty() {
        let about = &found.about;
        edits.push((end..end, format!("<rdf:Description xmlns:rdf=\"{RDF}\" rdf:about=\"{about}\">{added}</rdf:Description>")));
    }
    edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut new = xml;
    for (range, value) in edits {
        new.replace_range(range, &value);
    }
    if new.len() + XMP.len() + 2 > u16::MAX as usize {
        // Packets carry blank padding for edits like this one.
        if let Some(trailer) = new.rfind("<?xpacket end") {
            let kept = new[..trailer].trim_end().len();
            new.replace_range(kept..trailer, "\n");
        }
    }
    let mut out = with_packet(bytes, Some(new.as_bytes()))?;
    if out.len() == bytes.len() {
        // The modified time is kept, so sync tools need the size to notice the change.
        new.push(' ');
        out = with_packet(bytes, Some(new.as_bytes()))?;
    }
    if parse(&out)? != *wanted {
        return Err("failed".into());
    }
    Ok(Some(out))
}

/// The title and tags to show; none for files that are not readable JPEGs.
pub fn read(path: &Path) -> Labels {
    let mut head = [0; 2];
    let jpeg = File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && head == [0xff, 0xd8];
    if !jpeg {
        return Labels::default();
    }
    fs::read(path).ok().and_then(|b| parse(&b).ok()).unwrap_or_default()
}

/// Copies the title and tags of a JPEG onto a newly encoded JPEG; best effort.
pub fn carry(src: &Path, bytes: Vec<u8>) -> Vec<u8> {
    relabel(&bytes, &read(src)).ok().flatten().unwrap_or(bytes)
}

fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() && !matches!(c, '\u{fffe}' | '\u{ffff}')).collect::<String>().trim().to_string()
}

impl Change {
    fn apply(&self, now: &Labels) -> Labels {
        let mut tags: Vec<String> = now.tags.clone();
        let remove: Vec<_> = self.remove.iter().map(|t| clean(t)).collect();
        tags.retain(|t| !remove.contains(&clean(t)));
        for tag in self.add.iter().map(|t| clean(t)).filter(|t| !t.is_empty()) {
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }
        Labels { title: self.title.as_deref().map_or_else(|| now.title.clone(), clean), tags }
    }
}

/// Replaces the file's contents through a finished copy beside it, keeping its dates, permissions
/// and system attributes. Nothing is replaced if the file changed after it was read.
fn replace(path: &Path, make: impl FnOnce(&[u8]) -> Result<Option<Vec<u8>>, String>) -> Result<Option<Undo>, String> {
    let io = |e: std::io::Error| reason(&e);
    if in_package(path) {
        return Err("protected".into());
    }
    let real = fs::canonicalize(path).map_err(io)?;
    let before = fs::metadata(&real).map_err(io)?;
    if before.permissions().readonly() {
        return Err("read_only_file".into());
    }
    let bytes = fs::read(&real).map_err(io)?;
    let Some(new) = make(&bytes)? else { return Ok(None) };
    let owned = |b: &[u8]| -> Result<Option<Vec<u8>>, String> { Ok(packet(b, &segments(b)?).map(<[u8]>::to_vec)) };
    let undo = Undo { path: path.to_path_buf(), old: owned(&bytes)?, new: owned(&new)? };

    let mut name = real.as_os_str().to_owned();
    name.push(format!(".{}.labels.part", std::process::id()));
    let tmp = PathBuf::from(name);
    let write = || -> Result<(), String> {
        fs::copy(&real, &tmp).map_err(io)?;
        let mut file = File::options().write(true).truncate(true).open(&tmp).map_err(io)?;
        file.write_all(&new).map_err(io)?;
        file.set_times(times(&before).map_err(io)?).map_err(io)?;
        file.sync_all().map_err(io)?;
        drop(file);
        let now = fs::metadata(&real).map_err(io)?;
        if now.len() != before.len() || now.modified().ok() != before.modified().ok() {
            return Err("changed".into());
        }
        fs::rename(&tmp, &real).map_err(io)
    };
    write().inspect_err(|_| drop(fs::remove_file(&tmp)))?;
    Ok(Some(undo))
}

fn times(meta: &fs::Metadata) -> std::io::Result<FileTimes> {
    let times = FileTimes::new().set_modified(meta.modified()?).set_accessed(meta.accessed()?);
    #[cfg(target_os = "macos")]
    let times = std::os::macos::fs::FileTimesExt::set_created(times, meta.created()?);
    #[cfg(windows)]
    let times = std::os::windows::fs::FileTimesExt::set_created(times, meta.created()?);
    Ok(times)
}

fn each<T>(
    items: &[T],
    path: impl Fn(&T) -> &Path,
    cancel: &AtomicBool,
    progress: impl Fn(Progress),
    run: impl Fn(&T) -> Result<Option<Undo>, String>,
) -> (Outcome, Vec<Undo>) {
    let mut outcome = Outcome { done: vec![], skipped: 0, failed: vec![], overwritten: 0, cancelled: false };
    let mut undo = Vec::new();
    for (done, item) in items.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            outcome.cancelled = true;
            break;
        }
        let path = path(item);
        let src = path.to_string_lossy().into_owned();
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        progress(Progress { done, total: items.len(), name });
        match run(item) {
            Ok(Some(u)) => {
                outcome.done.push(Done { from: src.clone(), to: src });
                undo.push(u);
            }
            Ok(None) => outcome.skipped += 1,
            Err(error) => outcome.failed.push(Failure { src, error }),
        }
    }
    (outcome, undo)
}

pub fn run(paths: &[PathBuf], change: &Change, cancel: &AtomicBool, progress: impl Fn(Progress)) -> (Outcome, Vec<Undo>) {
    each(paths, |p| p, cancel, progress, |p| {
        replace(p, |bytes| relabel(bytes, &change.apply(&parse(bytes)?)))
    })
}

pub fn undo(items: &[Undo], cancel: &AtomicBool, progress: impl Fn(Progress)) -> Outcome {
    each(items, |u| &u.path, cancel, progress, |u| {
        replace(&u.path, |bytes| {
            if packet(bytes, &segments(bytes)?) != u.new.as_deref() {
                return Err("changed".into());
            }
            with_packet(bytes, u.old.as_deref()).map(Some)
        })
    }).0
}

#[cfg(test)]
mod tests {
    use super::*;
    use little_exif::{exif_tag::ExifTag, filetype::FileExtension, metadata::Metadata, rational::uR64};

    const OTHERS: &str = r#"<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:exif="http://ns.adobe.com/exif/1.0/" xmp:CreateDate="2026-11-04T09:00:00+09:00" exif:GPSLatitude="37,30.5N"><dc:creator><rdf:Seq><rdf:li>Someone &amp; Co</rdf:li></rdf:Seq></dc:creator>"#;

    fn wrap(inner: &str) -> String {
        format!("<?xpacket begin=\"\u{feff}\" id=\"x\"?>\n<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"{RDF}\">{inner}</rdf:RDF></x:xmpmeta>\n   \n<?xpacket end=\"w\"?>")
    }

    /// A photo with a capture time and a place.
    fn photo() -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbImage::from_fn(32, 24, |x, y| image::Rgb([x as u8 * 7, y as u8 * 9, 40]))
            .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Jpeg).unwrap();
        let mut m = Metadata::new();
        m.set_tag(ExifTag::DateTimeOriginal("2026:11:04 09:00:00".into()));
        m.set_tag(ExifTag::GPSLatitudeRef("N".into()));
        m.set_tag(ExifTag::GPSLatitude(vec![uR64 { nominator: 37, denominator: 1 }; 3]));
        m.write_to_vec(&mut bytes, FileExtension::JPEG).unwrap();
        bytes
    }

    fn insert(bytes: &[u8], marker: u8, payload: &[u8]) -> Vec<u8> {
        let at = segments(bytes).unwrap().iter().rfind(|s| s.marker == 0xe1 || s.marker == 0xe0).unwrap().range.end;
        let mut out = bytes[..at].to_vec();
        out.extend([0xff, marker]);
        out.extend((payload.len() as u16 + 2).to_be_bytes());
        out.extend(payload);
        out.extend(&bytes[at..]);
        out
    }

    fn labels(title: &str, tags: &[&str]) -> Labels {
        Labels { title: title.into(), tags: tags.iter().map(|t| t.to_string()).collect() }
    }

    fn xml(bytes: &[u8]) -> String {
        String::from_utf8(packet(bytes, &segments(bytes).unwrap()).unwrap().to_vec()).unwrap()
    }

    #[test]
    fn adds_labels_without_touching_any_other_byte() {
        let before = photo();
        let wanted = labels("제주 <바다> & \"하늘\"", &["여행", "R&B", "a,b"]);
        let after = relabel(&before, &wanted).unwrap().unwrap();
        assert_eq!(parse(&after).unwrap(), wanted);
        // Taking the packet out again leaves exactly the original file.
        assert_eq!(with_packet(&after, None).unwrap(), before);
        assert!(relabel(&after, &wanted).unwrap().is_none(), "nothing to change");
        assert_eq!(image::load_from_memory(&after).unwrap(), image::load_from_memory(&before).unwrap());
    }

    #[test]
    fn replaces_only_the_two_properties_in_an_existing_packet() {
        let dc = r#"<dc:title><rdf:Alt><rdf:li xml:lang="ko">옛 제목</rdf:li><rdf:li xml:lang="x-default">Old</rdf:li></rdf:Alt></dc:title><dc:subject><rdf:Bag><rdf:li>one</rdf:li><rdf:li>R&amp;B</rdf:li></rdf:Bag></dc:subject>"#;
        let text = wrap(&format!("{OTHERS}{dc}</rdf:Description>"));
        let before = with_packet(&photo(), Some(text.as_bytes())).unwrap();
        assert_eq!(parse(&before).unwrap(), labels("Old", &["one", "R&B"]));

        let tagged = relabel(&before, &labels("Old", &["one", "R&B", "two"])).unwrap().unwrap();
        let (head, tail) = text.split_once("<dc:subject>").unwrap();
        let tail = tail.split_once("</dc:subject>").unwrap().1;
        assert!(xml(&tagged).starts_with(head), "title and everything before stay as written");
        assert!(xml(&tagged).trim_end().ends_with(tail));

        let cleared = relabel(&before, &labels("", &[])).unwrap().unwrap();
        assert_eq!(xml(&cleared).trim_end(), wrap(&format!("{OTHERS}</rdf:Description>")));
        let again = relabel(&cleared, &labels("New", &["x"])).unwrap().unwrap();
        assert!(xml(&again).contains(OTHERS));
        assert_eq!(parse(&again).unwrap(), labels("New", &["x"]));
    }

    #[test]
    fn handles_compact_packets_and_refuses_what_it_cannot_keep() {
        let own = r#"<r:Description xmlns:r="http://www.w3.org/1999/02/22-rdf-syntax-ns#" r:about="uuid:1" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="5"/>"#;
        let before = with_packet(&photo(), Some(wrap(own).as_bytes())).unwrap();
        let after = relabel(&before, &labels("T", &["a"])).unwrap().unwrap();
        assert!(xml(&after).contains(own) && xml(&after).contains("rdf:about=\"uuid:1\""));

        for inner in [
            format!("<rdf:Description xmlns:dc=\"{DC}\" dc:title=\"as attribute\"/>"),
            format!("<rdf:Description xmlns:dc=\"{DC}\"><dc:subject><rdf:Bag><rdf:li><rdf:value>q</rdf:value></rdf:li></rdf:Bag></dc:subject></rdf:Description>"),
            "<rdf:Description>".into(),
        ] {
            let bytes = with_packet(&photo(), Some(wrap(&inner).as_bytes())).unwrap();
            assert_eq!(relabel(&bytes, &labels("T", &[])).unwrap_err(), UNSUPPORTED, "{inner}");
        }
        assert_eq!(parse(b"\x89PNG").unwrap_err(), "not_jpeg");
        let huge = "x".repeat(70_000);
        assert_eq!(relabel(&photo(), &labels(&huge, &[])).unwrap_err(), "metadata_too_large");
    }

    #[test]
    fn same_length_change_still_changes_the_file_size() {
        let a = relabel(&photo(), &labels("aaa", &[])).unwrap().unwrap();
        let b = relabel(&a, &labels("bbb", &[])).unwrap().unwrap();
        assert_ne!(a.len(), b.len());
    }

    #[test]
    fn older_iptc_labels_are_kept_when_adding() {
        let mut data = b"\x1c\x02\x05\x00\x03Old\x1c\x02\x19\x00\x03one".to_vec();
        data.extend(b"\x1c\x02\x19\x00\x03two");
        let mut block = PHOTOSHOP.to_vec();
        block.extend(b"8BIM\x04\x04\x00\x00");
        block.extend((data.len() as u32).to_be_bytes());
        block.extend(&data);
        let before = insert(&photo(), 0xed, &block);
        assert_eq!(parse(&before).unwrap(), labels("Old", &["one", "two"]));
        let change = Change { title: None, add: vec!["three".into(), "one".into()], remove: vec!["two".into()] };
        let wanted = change.apply(&parse(&before).unwrap());
        let after = relabel(&before, &wanted).unwrap().unwrap();
        assert_eq!(parse(&after).unwrap(), labels("Old", &["one", "three"]));
        let cleared = relabel(&before, &labels("", &[])).unwrap().unwrap();
        assert_eq!(parse(&cleared).unwrap(), labels("", &[]));
        assert_eq!(with_packet(&cleared, None).unwrap(), before);
    }

    #[test]
    fn index_of_further_images_stays_right() {
        for (order, late) in [(*b"II*\0", false), (*b"MM\0*", true)] {
            let num = |v: u32| if order[0] == b'I' { v.to_le_bytes() } else { v.to_be_bytes() };
            let short = |v: u16| if order[0] == b'I' { v.to_le_bytes() } else { v.to_be_bytes() };
            let mut tiff = order.to_vec();
            tiff.extend(num(8));
            tiff.extend(short(1));
            tiff.extend([short(0xb002), short(7)].concat());
            tiff.extend([num(32), num(26), num(0)].concat());
            let entries = tiff.len();
            assert_eq!(entries, 26);
            tiff.extend([0; 32]);
            let mut bytes = insert(&photo(), 0xe2, &[MPF, &tiff].concat());
            if late {
                bytes = insert_after_mpf(&bytes, wrap("<rdf:Description/>").as_bytes());
            }
            let size = bytes.len();
            let base = |b: &[u8]| segments(b).unwrap().iter().find(|s| is(s, b, 0xe2, MPF)).unwrap().range.start + 8;
            let at = base(&bytes) + entries;
            bytes[at + 4..at + 8].copy_from_slice(&num(size as u32));
            let offset = (size - base(&bytes)) as u32;
            bytes[at + 20..at + 24].copy_from_slice(&num(9));
            bytes[at + 24..at + 28].copy_from_slice(&num(offset));
            bytes.extend(b"\xff\xd8SECOND");

            let after = relabel(&bytes, &labels("제목", &["태그"])).unwrap().unwrap();
            let read = |at: usize| {
                let b: [u8; 4] = after[at..at + 4].try_into().unwrap();
                (if order[0] == b'I' { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }) as usize
            };
            let at = base(&after) + entries;
            assert_eq!(read(at + 4), after.len() - 8, "main image size");
            assert_eq!(&after[base(&after) + read(at + 24)..], b"\xff\xd8SECOND");
            let old = packet(&bytes, &segments(&bytes).unwrap()).map(<[u8]>::to_vec);
            assert_eq!(with_packet(&after, old.as_deref()).unwrap(), bytes);
        }
    }

    fn insert_after_mpf(bytes: &[u8], packet: &[u8]) -> Vec<u8> {
        let at = segments(bytes).unwrap().iter().find(|s| is(s, bytes, 0xe2, MPF)).unwrap().range.end;
        let payload = [XMP, packet].concat();
        let mut out = bytes[..at].to_vec();
        out.extend([0xff, 0xe1]);
        out.extend((payload.len() as u16 + 2).to_be_bytes());
        out.extend(payload);
        out.extend(&bytes[at..]);
        out
    }

    #[test]
    fn files_keep_their_dates_and_undo_restores_every_byte() {
        let dir = std::env::temp_dir().join(format!("imageplus-labels-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (a, b, c) = (dir.join("a.jpg"), dir.join("b.jpg"), dir.join("c.jpg"));
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::new(1_600_000_000, 0);
        for p in [&a, &b] {
            fs::write(p, photo()).unwrap();
            File::options().write(true).open(p).unwrap().set_times(FileTimes::new().set_modified(old)).unwrap();
        }
        fs::write(&c, "not a photo").unwrap();
        #[cfg(target_os = "macos")]
        assert!(std::process::Command::new("/usr/bin/xattr").args(["-w", "com.example.note", "keep"]).arg(&a).status().unwrap().success());
        let created = fs::metadata(&a).unwrap().created().ok();
        let change = Change { title: Some("제목".into()), add: vec!["여행".into()], remove: vec![] };
        let paths = [a.clone(), b.clone(), c.clone()];
        let (out, undo_list) = run(&paths, &change, &AtomicBool::new(false), |_| {});
        assert_eq!((out.done.len(), out.failed.len()), (2, 1));
        assert_eq!(out.failed[0].error, "not_jpeg");
        assert_eq!(fs::read(&c).unwrap(), b"not a photo");
        assert_eq!(parse(&fs::read(&a).unwrap()).unwrap(), labels("제목", &["여행"]));
        let meta = fs::metadata(&a).unwrap();
        assert_eq!((meta.modified().unwrap(), meta.created().ok()), (old, created));
        #[cfg(target_os = "macos")]
        assert_eq!(std::process::Command::new("/usr/bin/xattr").args(["-p", "com.example.note"]).arg(&a).output().unwrap().stdout, b"keep\n");
        let (same, _) = run(&paths[..2], &change, &AtomicBool::new(false), |_| {});
        assert_eq!((same.done.len(), same.skipped), (0, 2));

        // A photo changed elsewhere since is left alone.
        let other = relabel(&fs::read(&b).unwrap(), &labels("other", &[])).unwrap().unwrap();
        fs::write(&b, &other).unwrap();
        let back = undo(&undo_list, &AtomicBool::new(false), |_| {});
        assert_eq!((back.done.len(), back.failed[0].error.as_str()), (1, "changed"));
        assert_eq!(fs::read(&a).unwrap(), photo());
        assert_eq!(fs::read(&b).unwrap(), other);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3, "no temporary files left");
        fs::remove_dir_all(&dir).unwrap();
    }
}
