//! Engine-neutral core of the WHATWG `TextEncoder` / `TextDecoder` globals (UTF-8 encoding;
//! UTF-8, UTF-16LE and UTF-16BE decoding with streaming, `fatal` and `ignoreBOM`). The classic
//! engine (`text_encoding_v8`) and the napi engines (`napi_engine::text_encoding`) bind it as
//! native classes. Strings cross as UTF-16 code units, which is what JS strings are.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
}

impl Encoding {
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "utf-8",
            Encoding::Utf16Le => "utf-16le",
            Encoding::Utf16Be => "utf-16be",
        }
    }
}

/// The WHATWG "get an encoding" lookup, restricted to the encodings implemented here.
pub fn encoding_for_label(label: &str) -> Option<Encoding> {
    let label = label
        .trim_matches(|c| matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' '))
        .to_ascii_lowercase();
    match label.as_str() {
        "unicode-1-1-utf-8" | "unicode11utf8" | "unicode20utf8" | "utf-8" | "utf8" | "x-unicode20utf8" => {
            Some(Encoding::Utf8)
        }
        "unicodefffe" | "utf-16be" => Some(Encoding::Utf16Be),
        "csunicode" | "iso-10646-ucs-2" | "ucs-2" | "unicode" | "unicodefeff" | "utf-16" | "utf-16le" => {
            Some(Encoding::Utf16Le)
        }
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct DecodeError;

pub const STATE_SIZE: usize = 18;

pub const DECODE_ERROR_MESSAGE: &str = "The encoded data was not valid";
pub const INPUT_TYPE_MESSAGE: &str =
    "The \"input\" argument must be an ArrayBuffer, SharedArrayBuffer or ArrayBufferView";
pub const DESTINATION_TYPE_MESSAGE: &str = "The \"destination\" argument must be an instance of Uint8Array";
pub const OPTIONS_TYPE_MESSAGE: &str = "The \"options\" argument must be an object";
pub const ILLEGAL_INVOCATION: &str = "Illegal invocation";

pub fn unsupported_label_message(label: &str) -> String {
    format!("The encoding \"{label}\" is not supported")
}

pub struct Decoder {
    pub encoding: Encoding,
    pub fatal: bool,
    pub ignore_bom: bool,
    do_not_flush: bool,
    bom_seen: bool,
    utf8_code_point: u32,
    utf8_bytes_seen: u8,
    utf8_bytes_needed: u8,
    utf8_lower: u8,
    utf8_upper: u8,
    utf16_lead_byte: Option<u8>,
    utf16_lead_surrogate: Option<u16>,
}

enum Step {
    Continue,
    Emit(u32),
    Error,
    /// An error after which the given bytes are processed again.
    ErrorReprocess([u8; 2], usize),
}

impl Decoder {
    pub fn new(encoding: Encoding, fatal: bool, ignore_bom: bool) -> Self {
        Decoder {
            encoding,
            fatal,
            ignore_bom,
            do_not_flush: false,
            bom_seen: false,
            utf8_code_point: 0,
            utf8_bytes_seen: 0,
            utf8_bytes_needed: 0,
            utf8_lower: 0x80,
            utf8_upper: 0xBF,
            utf16_lead_byte: None,
            utf16_lead_surrogate: None,
        }
    }

    fn reset(&mut self) {
        *self = Decoder::new(self.encoding, self.fatal, self.ignore_bom);
    }

    /// The whole decoder as bytes, so an engine can keep it in a GC-owned buffer.
    pub fn to_bytes(&self) -> [u8; STATE_SIZE] {
        let mut b = [0u8; STATE_SIZE];
        b[0] = match self.encoding {
            Encoding::Utf8 => 0,
            Encoding::Utf16Le => 1,
            Encoding::Utf16Be => 2,
        };
        b[1] = self.fatal as u8;
        b[2] = self.ignore_bom as u8;
        b[3] = self.do_not_flush as u8;
        b[4] = self.bom_seen as u8;
        b[5..9].copy_from_slice(&self.utf8_code_point.to_le_bytes());
        b[9] = self.utf8_bytes_seen;
        b[10] = self.utf8_bytes_needed;
        b[11] = self.utf8_lower;
        b[12] = self.utf8_upper;
        b[13] = self.utf16_lead_byte.is_some() as u8;
        b[14] = self.utf16_lead_byte.unwrap_or(0);
        b[15] = self.utf16_lead_surrogate.is_some() as u8;
        b[16..18].copy_from_slice(&self.utf16_lead_surrogate.unwrap_or(0).to_le_bytes());
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() < STATE_SIZE {
            return None;
        }
        let encoding = match b[0] {
            0 => Encoding::Utf8,
            1 => Encoding::Utf16Le,
            2 => Encoding::Utf16Be,
            _ => return None,
        };
        Some(Decoder {
            encoding,
            fatal: b[1] != 0,
            ignore_bom: b[2] != 0,
            do_not_flush: b[3] != 0,
            bom_seen: b[4] != 0,
            utf8_code_point: u32::from_le_bytes([b[5], b[6], b[7], b[8]]),
            utf8_bytes_seen: b[9],
            utf8_bytes_needed: b[10],
            utf8_lower: b[11],
            utf8_upper: b[12],
            utf16_lead_byte: (b[13] != 0).then_some(b[14]),
            utf16_lead_surrogate: (b[15] != 0).then(|| u16::from_le_bytes([b[16], b[17]])),
        })
    }

    /// `TextDecoder.prototype.decode(input, { stream })`: UTF-16 code units, or the error a fatal
    /// decoder throws as a TypeError.
    pub fn decode(&mut self, input: &[u8], stream: bool) -> Result<Vec<u16>, DecodeError> {
        if !self.do_not_flush {
            self.reset();
        }
        self.do_not_flush = stream;
        let mut out = Vec::with_capacity(input.len());
        for &byte in input {
            let mut pending: Option<([u8; 2], usize)> = None;
            let mut step = self.handle(Some(byte));
            loop {
                match step {
                    Step::Continue => {}
                    Step::Emit(cp) => self.emit(&mut out, cp),
                    Step::Error => self.error(&mut out)?,
                    Step::ErrorReprocess(bytes, n) => {
                        self.error(&mut out)?;
                        pending = Some((bytes, n));
                    }
                }
                match pending.take() {
                    Some((bytes, n)) => {
                        step = self.handle(Some(bytes[0]));
                        if n == 2 {
                            pending = Some(([bytes[1], 0], 1));
                        }
                    }
                    None => break,
                }
            }
        }
        if !stream {
            match self.handle(None) {
                Step::Error | Step::ErrorReprocess(..) => self.error(&mut out)?,
                Step::Emit(cp) => self.emit(&mut out, cp),
                Step::Continue => {}
            }
        }
        Ok(out)
    }

    fn error(&mut self, out: &mut Vec<u16>) -> Result<(), DecodeError> {
        if self.fatal {
            return Err(DecodeError);
        }
        self.emit(out, 0xFFFD);
        Ok(())
    }

    fn emit(&mut self, out: &mut Vec<u16>, cp: u32) {
        if !self.ignore_bom && !self.bom_seen {
            self.bom_seen = true;
            if cp == 0xFEFF {
                return;
            }
        }
        push_code_point(out, cp);
    }

    fn handle(&mut self, byte: Option<u8>) -> Step {
        match self.encoding {
            Encoding::Utf8 => self.handle_utf8(byte),
            Encoding::Utf16Le => self.handle_utf16(byte, false),
            Encoding::Utf16Be => self.handle_utf16(byte, true),
        }
    }

    fn handle_utf8(&mut self, byte: Option<u8>) -> Step {
        let Some(byte) = byte else {
            if self.utf8_bytes_needed != 0 {
                self.utf8_bytes_needed = 0;
                self.utf8_bytes_seen = 0;
                self.utf8_code_point = 0;
                return Step::Error;
            }
            return Step::Continue;
        };
        if self.utf8_bytes_needed == 0 {
            match byte {
                0x00..=0x7F => return Step::Emit(byte as u32),
                0xC2..=0xDF => {
                    self.utf8_bytes_needed = 1;
                    self.utf8_code_point = (byte & 0x1F) as u32;
                }
                0xE0..=0xEF => {
                    if byte == 0xE0 {
                        self.utf8_lower = 0xA0;
                    }
                    if byte == 0xED {
                        self.utf8_upper = 0x9F;
                    }
                    self.utf8_bytes_needed = 2;
                    self.utf8_code_point = (byte & 0xF) as u32;
                }
                0xF0..=0xF4 => {
                    if byte == 0xF0 {
                        self.utf8_lower = 0x90;
                    }
                    if byte == 0xF4 {
                        self.utf8_upper = 0x8F;
                    }
                    self.utf8_bytes_needed = 3;
                    self.utf8_code_point = (byte & 0x7) as u32;
                }
                _ => return Step::Error,
            }
            return Step::Continue;
        }
        if byte < self.utf8_lower || byte > self.utf8_upper {
            self.utf8_code_point = 0;
            self.utf8_bytes_needed = 0;
            self.utf8_bytes_seen = 0;
            self.utf8_lower = 0x80;
            self.utf8_upper = 0xBF;
            return Step::ErrorReprocess([byte, 0], 1);
        }
        self.utf8_lower = 0x80;
        self.utf8_upper = 0xBF;
        self.utf8_code_point = (self.utf8_code_point << 6) | (byte & 0x3F) as u32;
        self.utf8_bytes_seen += 1;
        if self.utf8_bytes_seen != self.utf8_bytes_needed {
            return Step::Continue;
        }
        let cp = self.utf8_code_point;
        self.utf8_code_point = 0;
        self.utf8_bytes_needed = 0;
        self.utf8_bytes_seen = 0;
        Step::Emit(cp)
    }

    fn handle_utf16(&mut self, byte: Option<u8>, big_endian: bool) -> Step {
        let Some(byte) = byte else {
            if self.utf16_lead_byte.is_some() || self.utf16_lead_surrogate.is_some() {
                self.utf16_lead_byte = None;
                self.utf16_lead_surrogate = None;
                return Step::Error;
            }
            return Step::Continue;
        };
        let Some(lead) = self.utf16_lead_byte.take() else {
            self.utf16_lead_byte = Some(byte);
            return Step::Continue;
        };
        let unit = if big_endian {
            ((lead as u16) << 8) | byte as u16
        } else {
            ((byte as u16) << 8) | lead as u16
        };
        if let Some(surrogate) = self.utf16_lead_surrogate.take() {
            if (0xDC00..=0xDFFF).contains(&unit) {
                return Step::Emit(0x10000 + (((surrogate - 0xD800) as u32) << 10) + (unit - 0xDC00) as u32);
            }
            let (hi, lo) = ((unit >> 8) as u8, (unit & 0xFF) as u8);
            let bytes = if big_endian { [hi, lo] } else { [lo, hi] };
            return Step::ErrorReprocess(bytes, 2);
        }
        match unit {
            0xD800..=0xDBFF => {
                self.utf16_lead_surrogate = Some(unit);
                Step::Continue
            }
            0xDC00..=0xDFFF => Step::Error,
            _ => Step::Emit(unit as u32),
        }
    }
}

fn push_code_point(out: &mut Vec<u16>, cp: u32) {
    if cp >= 0x10000 {
        let c = cp - 0x10000;
        out.push(0xD800 + (c >> 10) as u16);
        out.push(0xDC00 + (c & 0x3FF) as u16);
    } else {
        out.push(cp as u16);
    }
}

/// Code points of a JS string, lone surrogates replaced by U+FFFD (USVString conversion), with
/// the number of code units each consumed.
fn code_points(units: &[u16]) -> impl Iterator<Item = (u32, usize)> + '_ {
    let mut i = 0;
    std::iter::from_fn(move || {
        let u = *units.get(i)?;
        let item = if (0xD800..=0xDBFF).contains(&u) {
            match units.get(i + 1) {
                Some(&d) if (0xDC00..=0xDFFF).contains(&d) => {
                    (0x10000 + (((u - 0xD800) as u32) << 10) + (d - 0xDC00) as u32, 2)
                }
                _ => (0xFFFD, 1),
            }
        } else if (0xDC00..=0xDFFF).contains(&u) {
            (0xFFFD, 1)
        } else {
            (u as u32, 1)
        };
        i += item.1;
        Some(item)
    })
}

fn utf8_len(cp: u32) -> usize {
    match cp {
        0..=0x7F => 1,
        0x80..=0x7FF => 2,
        0x800..=0xFFFF => 3,
        _ => 4,
    }
}

fn write_utf8(cp: u32, dest: &mut [u8]) {
    match dest.len() {
        1 => dest[0] = cp as u8,
        2 => {
            dest[0] = 0xC0 | (cp >> 6) as u8;
            dest[1] = 0x80 | (cp & 0x3F) as u8;
        }
        3 => {
            dest[0] = 0xE0 | (cp >> 12) as u8;
            dest[1] = 0x80 | ((cp >> 6) & 0x3F) as u8;
            dest[2] = 0x80 | (cp & 0x3F) as u8;
        }
        _ => {
            dest[0] = 0xF0 | (cp >> 18) as u8;
            dest[1] = 0x80 | ((cp >> 12) & 0x3F) as u8;
            dest[2] = 0x80 | ((cp >> 6) & 0x3F) as u8;
            dest[3] = 0x80 | (cp & 0x3F) as u8;
        }
    }
}

/// `TextEncoder.prototype.encode`.
pub fn encode(units: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(units.len());
    for (cp, _) in code_points(units) {
        let start = out.len();
        let len = utf8_len(cp);
        out.resize(start + len, 0);
        write_utf8(cp, &mut out[start..]);
    }
    out
}

/// `TextEncoder.prototype.encodeInto`: (code units read, bytes written). Stops before the first
/// character that doesn't fit whole.
pub fn encode_into(units: &[u16], dest: &mut [u8]) -> (usize, usize) {
    let (mut read, mut written) = (0, 0);
    for (cp, consumed) in code_points(units) {
        let len = utf8_len(cp);
        if written + len > dest.len() {
            break;
        }
        write_utf8(cp, &mut dest[written..written + len]);
        written += len;
        read += consumed;
    }
    (read, written)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(units: &[u16]) -> String {
        String::from_utf16_lossy(units)
    }

    fn utf16(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn labels_are_case_and_whitespace_insensitive() {
        assert_eq!(encoding_for_label(" UTF-8\n"), Some(Encoding::Utf8));
        assert_eq!(encoding_for_label("unicode-1-1-utf-8"), Some(Encoding::Utf8));
        assert_eq!(encoding_for_label("utf-16"), Some(Encoding::Utf16Le));
        assert_eq!(encoding_for_label("UnicodeFFFE"), Some(Encoding::Utf16Be));
        assert_eq!(encoding_for_label("latin1"), None);
        assert_eq!(encoding_for_label("utf 8"), None);
    }

    #[test]
    fn utf8_round_trip_and_bom() {
        let bytes = encode(&utf16("h\u{20ac}\u{1f600}"));
        assert_eq!(bytes, vec![104, 226, 130, 172, 240, 159, 152, 128]);
        let mut d = Decoder::new(Encoding::Utf8, false, false);
        assert_eq!(s(&d.decode(&bytes, false).unwrap()), "h\u{20ac}\u{1f600}");
        assert_eq!(s(&d.decode(&[0xEF, 0xBB, 0xBF, 0x41], false).unwrap()), "A");
        let mut keep = Decoder::new(Encoding::Utf8, false, true);
        assert_eq!(keep.decode(&[0xEF, 0xBB, 0xBF, 0x41], false).unwrap(), vec![0xFEFF, 0x41]);
    }

    #[test]
    fn utf8_streaming_keeps_partial_sequences() {
        let bytes = encode(&utf16("\u{20ac}\u{1f600}"));
        let mut d = Decoder::new(Encoding::Utf8, true, false);
        let mut out = Vec::new();
        for b in &bytes {
            out.extend(d.decode(&[*b], true).unwrap());
        }
        out.extend(d.decode(&[], false).unwrap());
        assert_eq!(s(&out), "\u{20ac}\u{1f600}");
        // A BOM is only stripped at the start of a stream.
        let mut d = Decoder::new(Encoding::Utf8, false, false);
        let first = d.decode(&[0x41], true).unwrap();
        assert_eq!(d.decode(&[0xEF, 0xBB, 0xBF], false).unwrap(), vec![0xFEFF]);
        assert_eq!(first, vec![0x41]);
    }

    #[test]
    fn utf8_errors_replace_maximal_subparts_or_fail_when_fatal() {
        let mut d = Decoder::new(Encoding::Utf8, false, false);
        assert_eq!(s(&d.decode(&[0xFF], false).unwrap()), "\u{fffd}");
        assert_eq!(s(&d.decode(&[0xE2, 0x82, 0x41], false).unwrap()), "\u{fffd}A");
        assert_eq!(s(&d.decode(&[0xED, 0xA0, 0x80], false).unwrap()), "\u{fffd}\u{fffd}\u{fffd}");
        assert_eq!(s(&d.decode(&[0xC3], false).unwrap()), "\u{fffd}");
        let mut f = Decoder::new(Encoding::Utf8, true, false);
        assert_eq!(f.decode(&[0xC3], false), Err(DecodeError));
        assert_eq!(s(&f.decode(&[0xC3, 0xA9], false).unwrap()), "\u{e9}");
    }

    #[test]
    fn utf16_both_endians_with_streaming_and_errors() {
        let mut le = Decoder::new(Encoding::Utf16Le, false, false);
        assert_eq!(s(&le.decode(&[0xFF, 0xFE, 0x41, 0x00, 0x3D, 0xD8, 0x00, 0xDE], false).unwrap()), "A\u{1f600}");
        let mut be = Decoder::new(Encoding::Utf16Be, false, false);
        assert_eq!(s(&be.decode(&[0x00, 0x41, 0xD8, 0x3D], true).unwrap()), "A");
        assert_eq!(s(&be.decode(&[0xDE, 0x00], false).unwrap()), "\u{1f600}");
        // Odd trailing byte and a lone lead surrogate.
        assert_eq!(s(&le.decode(&[0x41, 0x00, 0x42], false).unwrap()), "A\u{fffd}");
        assert_eq!(s(&le.decode(&[0x3D, 0xD8, 0x41, 0x00], false).unwrap()), "\u{fffd}A");
        assert_eq!(s(&le.decode(&[0x00, 0xDC], false).unwrap()), "\u{fffd}");
        let mut fatal = Decoder::new(Encoding::Utf16Be, true, false);
        assert_eq!(fatal.decode(&[0xD8, 0x3D], false), Err(DecodeError));
    }

    #[test]
    fn state_survives_a_byte_round_trip_mid_stream() {
        let mut d = Decoder::new(Encoding::Utf16Be, false, true);
        assert_eq!(s(&d.decode(&[0xD8, 0x3D, 0xDE], true).unwrap()), "");
        let mut restored = Decoder::from_bytes(&d.to_bytes()).unwrap();
        assert_eq!(s(&restored.decode(&[0x00], false).unwrap()), "\u{1f600}");
        let mut u = Decoder::new(Encoding::Utf8, true, false);
        u.decode(&[0xF0, 0x9F], true).unwrap();
        let mut restored = Decoder::from_bytes(&u.to_bytes()).unwrap();
        assert_eq!(s(&restored.decode(&[0x98, 0x80], false).unwrap()), "\u{1f600}");
        assert!(restored.fatal);
    }

    #[test]
    fn encode_into_stops_before_a_partial_character() {
        let units = utf16("a\u{20ac}\u{1f600}");
        let mut dest = [0u8; 5];
        assert_eq!(encode_into(&units, &mut dest), (2, 4));
        let mut big = [0u8; 8];
        assert_eq!(encode_into(&units, &mut big), (4, 8));
        assert_eq!(encode(&[0xD800, 0x41]), vec![0xEF, 0xBF, 0xBD, 0x41]);
    }
}
