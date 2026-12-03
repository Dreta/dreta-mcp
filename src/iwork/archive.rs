//! A Pages, Keynote or Numbers file opened into its objects.
//!
//! The file is a zip. Its `Index/*.iwa` files hold the document: each is a run of chunks, a
//! zero byte, a three-byte length and a raw Snappy block. Unpacked and joined, they are a
//! series of objects, each a length-prefixed `TSP.ArchiveInfo` naming the object's id and the
//! type and length of the messages that follow it. A document saved as a package has its
//! `Index` folder zipped again, as `Index.zip`, and may sit inside one more folder.

use super::pb::{self, Msg};
use std::collections::HashMap;
use std::io::{Read, Seek};

pub struct Object {
    pub ty: u32,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct Objects {
    map: HashMap<u64, Object>,
}

impl Objects {
    pub fn get(&self, id: u64) -> Option<(u32, Msg<'_>)> {
        self.map.get(&id).map(|o| (o.ty, Msg(&o.data)))
    }

    pub fn msg(&self, id: u64) -> Option<Msg<'_>> {
        self.get(id).map(|(_, m)| m)
    }

    pub fn iter(&self) -> impl Iterator<Item = (u64, u32, Msg<'_>)> {
        self.map.iter().map(|(id, o)| (*id, o.ty, Msg(&o.data)))
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
}

/// The largest an `.iwa` may unpack to. Real documents are far below this; it only keeps a
/// damaged or hostile file from taking all the memory.
const MAX_UNPACKED: usize = 512 * 1024 * 1024;

pub fn open<R: Read + Seek>(reader: R) -> Result<Objects, String> {
    open_inside(reader, 0)
}

const DAMAGED: &str = "This document is damaged, so it can't be read.";

/// Opens the document's zip, or at `depth` the `Index.zip` inside it.
fn open_inside<R: Read + Seek>(reader: R, depth: usize) -> Result<Objects, String> {
    let mut zip = zip::ZipArchive::new(reader).map_err(|_| {
        if depth > 0 {
            DAMAGED.to_string()
        } else {
            "This file isn't a Pages, Keynote or Numbers document that can be read: it isn't a zip archive."
                .to_string()
        }
    })?;
    let names: Vec<String> = zip.file_names().map(str::to_string).collect();

    // A protected document has a password hint file, or its parts stored with an encryption
    // method zip doesn't know.
    // The zip crate has no name for Apple's method and deprecates every way of naming one
    // it doesn't know, so its number is compared.
    #[allow(deprecated)]
    let encrypted = (0..zip.len()).any(|i| {
        zip.by_index_raw(i)
            .is_ok_and(|f| f.compression().to_u16() == 0x636b)
    });
    if encrypted || names.iter().any(|n| n.ends_with(".iwph") || n.ends_with(".iwpv2")) {
        return Err("This document is protected with a password, so it can't be read here.".into());
    }
    let iwa: Vec<String> = names
        .iter()
        .filter(|n| n.ends_with(".iwa") && n.contains("Index/"))
        .cloned()
        .collect();
    // Without its parts loose, a document keeps them zipped again in an Index.zip, the
    // outermost one when there are several.
    let index_zip = names
        .iter()
        .filter(|n| n.ends_with("Index.zip"))
        .min_by_key(|n| n.matches('/').count())
        .cloned();
    if let (true, Some(name), true) = (iwa.is_empty(), index_zip, depth < 2) {
        let mut inner = Vec::new();
        zip.by_name(&name)
            .map_err(|_| DAMAGED.to_string())?
            .take(MAX_UNPACKED as u64)
            .read_to_end(&mut inner)
            .map_err(|_| DAMAGED.to_string())?;
        return open_inside(std::io::Cursor::new(inner), depth + 1);
    }
    if iwa.is_empty() {
        let old = names.iter().any(|n| {
            let n = n.to_ascii_lowercase();
            n.ends_with("index.xml") || n.ends_with("index.xml.gz") || n.ends_with("index.apxl") || n.ends_with("index.apxl.gz")
        });
        return Err(if old {
            "This document is in the iWork '09 format, which can't be read here. Open it in Pages, Keynote or Numbers and save it again to update it.".into()
        } else {
            "This file doesn't look like a Pages, Keynote or Numbers document.".into()
        });
    }

    let mut objects = Objects::default();
    for name in iwa {
        let mut raw = Vec::new();
        let file = zip.by_name(&name);
        let Ok(file) = file else { continue };
        if file.take(MAX_UNPACKED as u64).read_to_end(&mut raw).is_err() {
            continue;
        }
        let Some(stream) = unchunk(&raw) else {
            if name.ends_with("Document.iwa") {
                return Err("This document is protected with a password, or damaged, so it can't be read here.".into());
            }
            continue;
        };
        read_objects(&stream, &mut objects);
    }
    if objects.len() == 0 {
        return Err("The document couldn't be read: it holds nothing recognizable.".into());
    }
    Ok(objects)
}

/// The chunks of an `.iwa`, unpacked and joined. `None` when it isn't chunked as expected.
pub fn unchunk(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < raw.len() {
        let header = raw.get(pos..pos + 4)?;
        if header[0] != 0 {
            return None;
        }
        let len = usize::from(header[1]) | usize::from(header[2]) << 8 | usize::from(header[3]) << 16;
        let chunk = raw.get(pos + 4..pos + 4 + len)?;
        pos += 4 + len;
        match snap::raw::Decoder::new().decompress_vec(chunk) {
            Ok(mut d) => out.append(&mut d),
            // Some writers store a chunk as is.
            Err(_) => out.extend_from_slice(chunk),
        }
        if out.len() > MAX_UNPACKED {
            return None;
        }
    }
    Some(out)
}

/// Every object in an unpacked stream. Only an object's first message is kept: the others, when
/// there are any, are changes to merge into it, which reading never needs.
pub fn read_objects(stream: &[u8], objects: &mut Objects) {
    let mut pos = 0;
    while pos < stream.len() {
        let Some(len) = pb::varint(stream, &mut pos).and_then(|l| usize::try_from(l).ok()) else {
            return;
        };
        let Some(info) = stream.get(pos..pos + len) else { return };
        pos += len;
        let info = Msg(info);
        let id = info.varint(1).unwrap_or(0);
        let mut first = true;
        for m in info.msgs(2) {
            let ty = m.u32(1).unwrap_or(0);
            let Some(length) = m.varint(3).and_then(|l| usize::try_from(l).ok()) else {
                return;
            };
            let Some(data) = stream.get(pos..pos + length) else { return };
            pos += length;
            if first && id != 0 && ty != 0 {
                objects.map.insert(id, Object { ty, data: data.to_vec() });
            }
            first = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iwork::pb::tests::Build;

    fn chunk(data: &[u8]) -> Vec<u8> {
        let packed = snap::raw::Encoder::new().compress_vec(data).unwrap();
        let mut out = vec![0, (packed.len() & 0xff) as u8, (packed.len() >> 8 & 0xff) as u8, (packed.len() >> 16) as u8];
        out.extend(packed);
        out
    }

    fn object(id: u64, ty: u64, payload: &[u8]) -> Vec<u8> {
        let info = Build::default()
            .int(1, id)
            .msg(2, Build::default().int(1, ty).int(3, payload.len() as u64));
        let mut out = Vec::new();
        // The length is a bare varint, written by hand here.
        let mut v = info.0.len() as u64;
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                break;
            }
            out.push(b | 0x80);
        }
        out.extend(&info.0);
        out.extend(payload);
        out
    }

    #[test]
    fn reads_objects_across_chunks() {
        let a = Build::default().str(1, "first");
        let b = Build::default().str(1, "second");
        let mut stream = object(1, 10000, &a.0);
        stream.extend(object(7, 2001, &b.0));
        // Split mid-object, as Apple's writer may.
        let (x, y) = stream.split_at(5);
        let mut raw = chunk(x);
        raw.extend(chunk(y));

        let joined = unchunk(&raw).unwrap();
        let mut objects = Objects::default();
        read_objects(&joined, &mut objects);
        assert_eq!(objects.len(), 2);
        let (ty, m) = objects.get(7).unwrap();
        assert_eq!(ty, 2001);
        assert_eq!(m.str(1).as_deref(), Some("second"));
    }

    #[test]
    fn refuses_what_isnt_chunked() {
        assert!(unchunk(&[1, 2, 3, 4]).is_none());
    }
}
