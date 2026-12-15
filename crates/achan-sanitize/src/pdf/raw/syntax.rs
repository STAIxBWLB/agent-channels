// Parse the supported object syntax directly into lopdf values. Scanning a
// parsed dictionary cannot recover a comment, duplicate key or skipped token.
use super::{Error, Result};
use lopdf::{Dictionary, Object, Stream, StringFormat};

fn space(b: u8) -> bool {
    matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
}

fn ordinary(b: u8) -> bool {
    !space(b) && !b"()<>[]{}/%".contains(&b)
}

fn digit(b: u8) -> Result<u8> {
    (b as char)
        .to_digit(16)
        .map(|n| n as u8)
        .ok_or(Error::Invalid)
}

#[derive(Clone, Copy)]
pub(super) struct Input<'a> {
    pub rest: &'a [u8],
    pub discarded: usize,
    pub tokens: usize,
}

impl<'a> Input<'a> {
    pub fn eat(&mut self, bytes: &[u8]) -> bool {
        if let Some(rest) = self.rest.strip_prefix(bytes) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    fn whitespace(&mut self) {
        while let Some((&b, rest)) = self.rest.split_first() {
            if !space(b) {
                break;
            }
            self.rest = rest;
        }
    }

    fn byte(&mut self) -> Result<u8> {
        let (&byte, rest) = self.rest.split_first().ok_or(Error::Invalid)?;
        self.rest = rest;
        Ok(byte)
    }

    fn eol(&mut self) -> bool {
        self.eat(b"\r\n") || self.eat(b"\n") || self.eat(b"\r")
    }

    fn line(&mut self) -> &'a [u8] {
        let len = self
            .rest
            .iter()
            .position(|&b| matches!(b, b'\r' | b'\n'))
            .unwrap_or(self.rest.len());
        let (line, rest) = self.rest.split_at(len);
        self.rest = rest;
        self.eol();
        line
    }

    pub fn header(&mut self) -> Result<()> {
        let line = self.line();
        if !matches!(
            line.get(..8),
            Some([b'%', b'P', b'D', b'F', b'-', b'1', b'.', b'0'..=b'7']) | Some(b"%PDF-2.0")
        ) {
            return Err(Error::Invalid);
        }
        self.discarded += usize::from(line.len() != 8);
        if self.eat(b"%") {
            let marker = self.line();
            self.discarded += usize::from(marker.len() != 4 || marker.iter().any(|&b| b < 128));
        }
        Ok(())
    }

    pub fn finish_revision(&mut self) -> Result<()> {
        loop {
            self.whitespace();
            if self.eat(b"%%EOF") {
                self.eol();
                return Ok(());
            }
            if !self.eat(b"%") {
                return Err(Error::Invalid);
            }
            self.line();
            self.discarded += 1;
        }
    }

    pub fn skip(&mut self) {
        self.whitespace();
        while self.eat(b"%") {
            self.line();
            self.discarded += 1;
            self.whitespace();
        }
    }

    fn word(&mut self) -> &'a [u8] {
        let len = self
            .rest
            .iter()
            .position(|&b| !ordinary(b))
            .unwrap_or(self.rest.len());
        let (word, rest) = self.rest.split_at(len);
        self.rest = rest;
        word
    }

    pub fn token(&mut self) -> Result<&'a [u8]> {
        self.skip();
        let word = self.word();
        if word.is_empty() {
            return Err(Error::Invalid);
        }
        Ok(word)
    }

    pub fn number(&mut self) -> Result<usize> {
        let token = self.token()?;
        if !token.iter().all(u8::is_ascii_digit) {
            return Err(Error::Invalid);
        }
        std::str::from_utf8(token)
            .ok()
            .and_then(|n| n.parse().ok())
            .ok_or(Error::Invalid)
    }

    fn name(&mut self) -> Result<Vec<u8>> {
        let mut word = self.word().iter().copied();
        let mut key = Vec::new();
        while let Some(b) = word.next() {
            if b == b'#' {
                let hi = digit(word.next().ok_or(Error::Invalid)?)?;
                let lo = digit(word.next().ok_or(Error::Invalid)?)?;
                key.push(hi * 16 + lo);
            } else {
                key.push(b);
            }
        }
        if key.contains(&0) {
            return Err(Error::Invalid);
        }
        Ok(key)
    }

    fn string(&mut self) -> Result<Object> {
        let mut text = Vec::new();
        let mut depth = 0;
        loop {
            let byte = match self.byte()? {
                b'(' => {
                    depth += 1;
                    b'('
                }
                b')' if depth == 0 => break,
                b')' => {
                    depth -= 1;
                    b')'
                }
                b'\r' => {
                    self.eat(b"\n");
                    b'\n'
                }
                b'\\' if self.eol() => continue,
                b'\\' => match self.byte()? {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'b' => 8,
                    b'f' => 12,
                    b @ b'0'..=b'7' => {
                        let mut n = b - b'0';
                        for _ in 0..2 {
                            if !matches!(self.rest.first(), Some(b'0'..=b'7')) {
                                break;
                            }
                            n = (n << 3) | (self.byte()? - b'0');
                        }
                        n
                    }
                    b => b,
                },
                b => b,
            };
            text.push(byte);
        }
        Ok(Object::string_literal(text))
    }

    fn hex(&mut self) -> Result<Object> {
        let mut value = Vec::new();
        loop {
            self.whitespace();
            if self.eat(b">") {
                break;
            }
            let hi = digit(self.byte()?)?;
            self.whitespace();
            if self.eat(b">") {
                value.push(hi * 16);
                break;
            }
            value.push(hi * 16 + digit(self.byte()?)?);
        }
        Ok(Object::String(value, StringFormat::Hexadecimal))
    }

    fn numeric(&mut self, bytes: &[u8]) -> Result<Object> {
        let s = std::str::from_utf8(bytes).map_err(|_| Error::Invalid)?;
        if bytes.contains(&b'.') && !bytes.contains(&b'e') && !bytes.contains(&b'E') {
            let n = s.parse::<f32>().map_err(|_| Error::Invalid)?;
            return n
                .is_finite()
                .then_some(Object::Real(n))
                .ok_or(Error::Invalid);
        }
        let n = s.parse::<i64>().map_err(|_| Error::Invalid)?;
        // Commit lookahead (including any comments) only for a reference.
        let mut next = *self;
        if let Ok(generation) = next.number()
            && next.token().ok() == Some(b"R")
        {
            *self = next;
            return Ok(Object::Reference((
                n.try_into().map_err(|_| Error::Invalid)?,
                generation.try_into().map_err(|_| Error::Invalid)?,
            )));
        }
        Ok(Object::Integer(n))
    }

    pub fn value(&mut self, depth: usize) -> Result<Object> {
        self.tokens += 1;
        if depth > 48 || self.tokens > 250_000 {
            return Err(Error::Limit);
        }
        self.skip();
        if self.eat(b"<<") {
            let mut dict = Dictionary::new();
            loop {
                self.skip();
                if self.eat(b">>") {
                    break;
                }
                if !self.eat(b"/") {
                    return Err(Error::Invalid);
                }
                let key = self.name()?;
                if dict.has(&key) {
                    return Err(Error::Invalid);
                }
                dict.set(key, self.value(depth + 1)?);
            }
            Ok(Object::Dictionary(dict))
        } else if self.eat(b"[") {
            let mut items = Vec::new();
            loop {
                self.skip();
                if self.eat(b"]") {
                    break;
                }
                items.push(self.value(depth + 1)?);
            }
            Ok(Object::Array(items))
        } else if self.eat(b"/") {
            self.name().map(Object::Name)
        } else if self.eat(b"(") {
            self.string()
        } else if self.eat(b"<") {
            self.hex()
        } else {
            match self.token()? {
                b"true" => Ok(Object::Boolean(true)),
                b"false" => Ok(Object::Boolean(false)),
                b"null" => Ok(Object::Null),
                other => self.numeric(other),
            }
        }
    }

    pub fn indirect(&mut self) -> Result<Object> {
        if self.token()? != b"obj" {
            return Err(Error::Invalid);
        }
        let mut value = self.value(0)?;
        self.skip();
        if self.eat(b"stream") {
            let Object::Dictionary(dict) = value else {
                return Err(Error::Invalid);
            };
            let len = super::integer(&dict, b"Length")?;
            if !self.eol() || len > self.rest.len() {
                return Err(Error::Invalid);
            }
            // Never look for keywords or comments inside binary or page data.
            let (data, rest) = self.rest.split_at(len);
            self.rest = rest;
            self.eol();
            if !self.eat(b"endstream") {
                return Err(Error::Invalid);
            }
            value = Object::Stream(Stream::new(dict, data.to_vec()));
        }
        if self.token()? != b"endobj" {
            return Err(Error::Invalid);
        }
        Ok(value)
    }
}
