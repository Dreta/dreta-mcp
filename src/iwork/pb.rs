//! Just enough protobuf to read Apple's messages by field number, without their schemas.
//! Apple doesn't publish them, and only a few dozen fields matter here, so each is read where
//! it is used. Anything malformed reads as missing, never as a crash.

/// One protobuf message, as bytes.
#[derive(Clone, Copy, Default)]
pub struct Msg<'a>(pub &'a [u8]);

#[derive(Clone, Copy)]
pub enum Val<'a> {
    Varint(u64),
    /// Eight or four bytes, which nothing read here needs.
    Fixed64,
    Bytes(&'a [u8]),
    Fixed32,
}

pub fn varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut out = 0u64;
    for shift in (0..64).step_by(7) {
        let b = *buf.get(*pos)?;
        *pos += 1;
        out |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(out);
        }
    }
    None
}

pub struct Fields<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Iterator for Fields<'a> {
    type Item = (u32, Val<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.buf.len() {
            return None;
        }
        let key = varint(self.buf, &mut self.pos)?;
        let field = u32::try_from(key >> 3).ok()?;
        let val = match key & 7 {
            0 => Val::Varint(varint(self.buf, &mut self.pos)?),
            1 => {
                self.buf.get(self.pos..self.pos + 8)?;
                self.pos += 8;
                Val::Fixed64
            }
            2 => {
                let len = usize::try_from(varint(self.buf, &mut self.pos)?).ok()?;
                let b = self.buf.get(self.pos..self.pos.checked_add(len)?)?;
                self.pos += len;
                Val::Bytes(b)
            }
            5 => {
                self.buf.get(self.pos..self.pos + 4)?;
                self.pos += 4;
                Val::Fixed32
            }
            // Groups are long gone from protobuf, and Apple doesn't use them.
            _ => {
                self.pos = self.buf.len();
                return None;
            }
        };
        Some((field, val))
    }
}

impl<'a> Msg<'a> {
    pub fn fields(self) -> Fields<'a> {
        Fields { buf: self.0, pos: 0 }
    }

    pub fn all(self, n: u32) -> impl Iterator<Item = Val<'a>> {
        self.fields().filter(move |(f, _)| *f == n).map(|(_, v)| v)
    }

    fn last(self, n: u32) -> Option<Val<'a>> {
        self.all(n).last()
    }

    pub fn varint(self, n: u32) -> Option<u64> {
        match self.last(n)? {
            Val::Varint(v) => Some(v),
            _ => None,
        }
    }

    pub fn u32(self, n: u32) -> Option<u32> {
        self.varint(n).and_then(|v| u32::try_from(v).ok())
    }

    pub fn bool(self, n: u32) -> Option<bool> {
        self.varint(n).map(|v| v != 0)
    }

    pub fn bytes(self, n: u32) -> Option<&'a [u8]> {
        match self.last(n)? {
            Val::Bytes(b) => Some(b),
            _ => None,
        }
    }

    pub fn str(self, n: u32) -> Option<String> {
        self.bytes(n).map(|b| String::from_utf8_lossy(b).into_owned())
    }

    pub fn strings(self, n: u32) -> Vec<String> {
        self.all(n)
            .filter_map(|v| match v {
                Val::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
                _ => None,
            })
            .collect()
    }

    /// An embedded message. Several of the same field are merged, as protobuf merges them.
    pub fn msg(self, n: u32) -> Option<Msg<'a>> {
        self.bytes(n).map(Msg)
    }

    pub fn msgs(self, n: u32) -> impl Iterator<Item = Msg<'a>> {
        self.all(n).filter_map(|v| match v {
            Val::Bytes(b) => Some(Msg(b)),
            _ => None,
        })
    }

    /// A `TSP.Reference`: the id of another object.
    pub fn reference(self, n: u32) -> Option<u64> {
        self.msg(n).and_then(|m| m.varint(1)).filter(|id| *id != 0)
    }

    pub fn references(self, n: u32) -> Vec<u64> {
        self.msgs(n).filter_map(|m| m.varint(1)).filter(|id| *id != 0).collect()
    }

    /// A repeated number field, packed or not.
    pub fn varints(self, n: u32) -> Vec<u64> {
        let mut out = Vec::new();
        for v in self.all(n) {
            match v {
                Val::Varint(x) => out.push(x),
                Val::Bytes(b) => {
                    let mut pos = 0;
                    while pos < b.len() {
                        match varint(b, &mut pos) {
                            Some(x) => out.push(x),
                            None => break,
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Builds messages for tests.
    #[derive(Default)]
    pub struct Build(pub Vec<u8>);

    impl Build {
        fn key(&mut self, n: u32, wire: u64) {
            self.put_varint((u64::from(n) << 3) | wire);
        }
        fn put_varint(&mut self, mut v: u64) {
            loop {
                let b = (v & 0x7f) as u8;
                v >>= 7;
                if v == 0 {
                    self.0.push(b);
                    break;
                }
                self.0.push(b | 0x80);
            }
        }
        pub fn int(mut self, n: u32, v: u64) -> Self {
            self.key(n, 0);
            self.put_varint(v);
            self
        }
        pub fn bytes(mut self, n: u32, b: &[u8]) -> Self {
            self.key(n, 2);
            self.put_varint(b.len() as u64);
            self.0.extend_from_slice(b);
            self
        }
        pub fn str(self, n: u32, s: &str) -> Self {
            self.bytes(n, s.as_bytes())
        }
        pub fn msg(self, n: u32, m: Build) -> Self {
            self.bytes(n, &m.0)
        }
        pub fn reference(self, n: u32, id: u64) -> Self {
            self.msg(n, Build::default().int(1, id))
        }
        pub fn double(mut self, n: u32, v: f64) -> Self {
            self.key(n, 1);
            self.0.extend_from_slice(&v.to_le_bytes());
            self
        }
    }

    #[test]
    fn reads_fields_by_number() {
        let m = Build::default()
            .int(1, 300)
            .str(2, "hello")
            .reference(3, 42)
            .reference(3, 43)
            .double(4, 1.5)
            .bytes(5, &[1, 2, 0x80, 0x01]);
        let m = Msg(&m.0);
        assert_eq!(m.varint(1), Some(300));
        assert_eq!(m.str(2).as_deref(), Some("hello"));
        assert_eq!(m.references(3), vec![42, 43]);
        assert_eq!(m.varint(4), None);
        assert_eq!(m.varints(5), vec![1, 2, 128]);
        assert_eq!(m.varint(9), None);
    }

    #[test]
    fn malformed_reads_as_missing() {
        let m = Msg(&[0x0a, 0x05, 1, 2]);
        assert_eq!(m.bytes(1), None);
        assert_eq!(m.fields().count(), 0);
    }
}
