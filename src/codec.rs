//! Minimal binary encoding: LEB128 varints, length-prefixed bytes and strings.

use std::io;

#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn varint(&mut self, mut v: u64) {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                self.buf.push(byte);
                return;
            }
            self.buf.push(byte | 0x80);
        }
    }

    pub fn bytes(&mut self, b: &[u8]) {
        self.varint(b.len() as u64);
        self.buf.extend_from_slice(b);
    }

    pub fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }

    pub fn fixed(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }

    pub fn strs(&mut self, v: &[String]) {
        self.varint(v.len() as u64);
        for s in v {
            self.str(s);
        }
    }
}

pub struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf }
    }

    pub fn u8(&mut self) -> io::Result<u8> {
        let (&b, rest) = self.buf.split_first().ok_or_else(eof)?;
        self.buf = rest;
        Ok(b)
    }

    pub fn varint(&mut self) -> io::Result<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.u8()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(invalid("varint too long"))
    }

    pub fn u32(&mut self) -> io::Result<u32> {
        u32::try_from(self.varint()?).map_err(|_| invalid("u32 out of range"))
    }

    pub fn count(&mut self) -> io::Result<usize> {
        let n = usize::try_from(self.varint()?).map_err(|_| invalid("length out of range"))?;
        if n > self.buf.len() {
            return Err(eof());
        }
        Ok(n)
    }

    pub fn fixed(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if n > self.buf.len() {
            return Err(eof());
        }
        let (head, rest) = self.buf.split_at(n);
        self.buf = rest;
        Ok(head)
    }

    pub fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        Ok(self.fixed(N)?.try_into().expect("length checked"))
    }

    pub fn str(&mut self) -> io::Result<String> {
        let n = self.count()?;
        let b = self.fixed(n)?;
        String::from_utf8(b.to_vec()).map_err(|_| invalid("string is not UTF-8"))
    }

    pub fn strs(&mut self) -> io::Result<Vec<String>> {
        let n = self.count()?;
        (0..n).map(|_| self.str()).collect()
    }

    /// Checks a magic tag and a format byte.
    pub fn header(&mut self, magic: &[u8; 4], format: u8) -> io::Result<()> {
        if self.fixed(4)? != magic || self.u8()? != format {
            return Err(invalid("unknown magic or format version"));
        }
        Ok(())
    }

    pub fn finish(&self) -> io::Result<()> {
        if self.buf.is_empty() {
            Ok(())
        } else {
            Err(invalid("trailing bytes"))
        }
    }
}

pub fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

fn eof() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "truncated record")
}
