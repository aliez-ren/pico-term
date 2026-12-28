//! Reads JSON where it is, without memory for what is in it: what a server sends can be anything, and
//! only little of it matters. It may be in the PSRAM, see [`Reader`]. To write some, there is
//! [`Object`].

use core::cell::RefCell;
use core::fmt::{self, Debug, Display, Write};
use core::ops::Range;

use crate::fixed::cut;
use crate::psram::PsramStore;

/// Where a message is.
#[derive(Clone, Copy)]
enum Source<'a> {
    Memory(&'a [u8]),
    Stored(&'a dyn Bytes),
}

/// Something that is too long for the memory.
trait Bytes {
    fn byte(&self, at: usize) -> Option<u8>;

    /// Where the object, array or string ends that starts at `at`.
    fn end(&self, at: usize) -> Option<usize>;
}

/// Finds where an object, an array or a string ends, which may come in parts.
#[derive(Default)]
struct End {
    depth: usize,
    in_string: bool,
    is_escaped: bool,
}

impl End {
    /// Returns where in `bytes`, or `None` if it goes on after them.
    fn find(&mut self, bytes: &[u8]) -> Option<usize> {
        for (at, byte) in bytes.iter().enumerate() {
            if self.is_escaped {
                self.is_escaped = false;
                continue;
            }
            match byte {
                b'\\' => self.is_escaped = self.in_string,
                b'"' => self.in_string = !self.in_string,
                _ if self.in_string => continue,
                b'{' | b'[' => self.depth += 1,
                b'}' | b']' => self.depth -= 1,
                _ => continue,
            }
            if self.depth == 0 && !self.in_string {
                return Some(at + 1);
            }
        }
        None
    }
}

/// Reads a message in the PSRAM, a small part at a time.
pub struct Reader<'a> {
    /// Of the message, in the PSRAM.
    range: Range<usize>,
    window: RefCell<Window<'a>>,
}

struct Window<'a> {
    psram: &'a mut dyn PsramStore,
    /// Where `bytes` are in the message.
    start: usize,
    len: usize,
    bytes: [u8; WINDOW],
}

/// Most of what is read again and again fits, such as all about one terminal. Otherwise it would come
/// from the PSRAM each time.
const WINDOW: usize = 512;

impl Window<'_> {
    /// The bytes from `at` on, up to the end of the window, which moves there if it has none. `range` is
    /// that of the message.
    fn bytes_at(&mut self, at: usize, range: &Range<usize>) -> Option<&[u8]> {
        if at < self.start || at >= self.start + self.len {
            let len = range.len().checked_sub(at)?.min(WINDOW);
            (self.start, self.len) = (at, 0);
            if !self.psram.read(range.start + at, &mut self.bytes[..len]) {
                return None;
            }
            self.len = len;
        }
        Some(&self.bytes[at - self.start..self.len]).filter(|bytes| !bytes.is_empty())
    }
}

impl<'a> Reader<'a> {
    pub fn new(psram: &'a mut dyn PsramStore, range: Range<usize>) -> Self {
        let window = Window { psram, start: 0, len: 0, bytes: [0; WINDOW] };
        Self { range, window: RefCell::new(window) }
    }

    /// What the message says, or `null` if it is not a single value.
    #[must_use]
    pub fn json(&self) -> Json<'_> {
        let span = Span { source: Source::Stored(self), start: 0, end: self.range.len() };
        Json::whole(span).unwrap_or(Json::NULL)
    }

    /// The value that starts at a place that [`Json::place`] gave.
    #[must_use]
    pub(crate) fn json_at(&self, place: usize) -> Json<'_> {
        let span = Span { source: Source::Stored(self), start: place, end: self.range.len() };
        span.value_end(place).map_or(Json::NULL, |end| Json(Span { end, ..span }))
    }

    /// Copies the message to `area`, for when the next one comes. Returns where it is there, or `None`
    /// if it is too long.
    pub(crate) fn keep(self, area: Range<usize>) -> Option<Range<usize>> {
        let Window { psram, mut bytes, .. } = self.window.into_inner();
        let kept = area.start..area.start + self.range.len();
        for at in self.range.clone().step_by(WINDOW) {
            let part = &mut bytes[..WINDOW.min(self.range.end - at)];
            let to = area.start + (at - self.range.start);
            if kept.end > area.end || !psram.read(at, part) || !psram.write(to, part) {
                return None;
            }
        }
        Some(kept)
    }

    /// The string that `find` finds in the message.
    pub fn into_text(self, find: impl FnOnce(Json<'_>) -> Option<Str<'_>>) -> Option<LongText<'a>> {
        let Span { start, end, .. } = find(self.json())?.0;
        let range = self.range.start + start..self.range.start + end;
        Some(LongText { psram: self.window.into_inner().psram, range })
    }
}

impl Bytes for Reader<'_> {
    fn byte(&self, at: usize) -> Option<u8> {
        self.window.borrow_mut().bytes_at(at, &self.range)?.first().copied()
    }

    fn end(&self, mut at: usize) -> Option<usize> {
        let mut window = self.window.borrow_mut();
        let mut end = End::default();
        loop {
            let bytes = window.bytes_at(at, &self.range)?;
            match end.find(bytes) {
                Some(len) => return Some(at + len),
                None => at += bytes.len(),
            }
        }
    }
}

/// A part of a message.
#[derive(Clone, Copy)]
struct Span<'a> {
    source: Source<'a>,
    start: usize,
    end: usize,
}

impl<'a> Span<'a> {
    /// The byte at this place of the message, if that is in here.
    fn byte(self, at: usize) -> Option<u8> {
        if at >= self.end {
            return None;
        }
        match self.source {
            Source::Memory(bytes) => bytes.get(at).copied(),
            Source::Stored(bytes) => bytes.byte(at),
        }
    }

    fn bytes(self) -> impl Iterator<Item = u8> + 'a {
        (self.start..self.end).map_while(move |at| self.byte(at))
    }

    fn is(self, text: &str) -> bool {
        self.end - self.start == text.len() && self.bytes().eq(text.bytes())
    }

    /// Where the value ends that starts at `at`, or `None` if there is no whole one.
    fn value_end(self, at: usize) -> Option<usize> {
        let end = match self.byte(at)? {
            b'"' | b'{' | b'[' => match self.source {
                Source::Memory(bytes) => at + End::default().find(bytes.get(at..self.end)?)?,
                Source::Stored(bytes) => bytes.end(at)?,
            },
            _ => {
                let ends = |byte: u8| b",:]}\"[{ \t\r\n".contains(&byte);
                let mut end = at;
                while self.byte(end).is_some_and(|byte| !ends(byte)) {
                    end += 1;
                }
                end
            }
        };
        (end > at && end <= self.end).then_some(end)
    }
}

/// A value in a message. What is wrong in it is only found where it is read, and then missing.
#[derive(Clone, Copy)]
pub struct Json<'a>(Span<'a>);

impl<'a> Json<'a> {
    pub const NULL: Self = Json(Span { source: Source::Memory(b"null"), start: 0, end: 4 });

    /// `None` if it is not a single value.
    #[must_use]
    pub fn parse(message: &'a [u8]) -> Option<Self> {
        Self::whole(Span { source: Source::Memory(message), start: 0, end: message.len() })
    }

    fn whole(mut span: Span<'a>) -> Option<Self> {
        let is_space = |byte: u8| byte.is_ascii_whitespace();
        while span.byte(span.start).is_some_and(is_space) {
            span.start += 1;
        }
        let end = span.value_end(span.start)?;
        let rest = Span { start: end, ..span };
        rest.bytes().all(is_space).then_some(Self(Span { end, ..span }))
    }

    #[must_use]
    pub fn is_null(self) -> bool {
        self.0.is("null")
    }

    /// Where it is in the message, for [`Reader::json_at`].
    pub(crate) const fn place(self) -> usize {
        self.0.start
    }

    /// The member `key` of an object.
    #[must_use]
    pub fn get(self, key: &str) -> Option<Self> {
        let mut parts = Parts::of(self, b'{');
        while let (Some(name), Some(value)) = (parts.next(), parts.next()) {
            if name.as_str().is_some_and(|name| name == key) {
                return Some(value);
            }
        }
        None
    }

    /// The elements of an array.
    pub fn items(self) -> impl Iterator<Item = Self> {
        Parts::of(self, b'[')
    }

    #[must_use]
    pub fn is_true(self) -> bool {
        self.0.is("true")
    }

    #[must_use]
    pub fn as_str(self) -> Option<Str<'a>> {
        let Span { source, start, end } = self.0;
        // One that starts with a quote ends with another.
        (self.0.byte(start)? == b'"').then(|| Str(Span { source, start: start + 1, end: end - 1 }))
    }

    #[must_use]
    pub fn as_u64(self) -> Option<u64> {
        self.0.bytes().try_fold(0_u64, |number, byte| {
            let digit = char::from(byte).to_digit(10)?;
            number.checked_mul(10)?.checked_add(digit.into())
        })
    }
}

impl PartialEq for Json<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0.bytes().eq(other.0.bytes())
    }
}

impl Debug for Json<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.bytes().try_for_each(|byte| write!(f, "{}", byte.escape_ascii()))
    }
}

/// The string at `key` of an object.
pub(crate) fn str_at<'a>(value: Json<'a>, key: &str) -> Option<Str<'a>> {
    value.get(key)?.as_str()
}

/// As much of the same as fits, or an empty one.
pub(crate) fn cut_at<const N: usize>(value: Json<'_>, key: &str) -> heapless::String<N> {
    str_at(value, key).map_or_default(cut)
}

/// The elements of the array at `key` of an object.
pub(crate) fn array_at<'a>(value: Json<'a>, key: &str) -> impl Iterator<Item = Json<'a>> {
    value.get(key).unwrap_or(Json::NULL).items()
}

/// The number at `key` of an object, if it is not too large.
pub(crate) fn number_at<N: TryFrom<u64>>(value: Json<'_>, key: &str) -> Option<N> {
    value.get(key)?.as_u64()?.try_into().ok()
}

/// The values in an object or an array, one after another.
struct Parts<'a> {
    rest: Span<'a>,
}

impl<'a> Parts<'a> {
    /// None if `json` does not start with `open`.
    fn of(Json(span): Json<'a>, open: u8) -> Self {
        let inside = span.byte(span.start) == Some(open);
        Self { rest: Span { start: if inside { span.start + 1 } else { span.end }, ..span } }
    }
}

impl<'a> Iterator for Parts<'a> {
    type Item = Json<'a>;

    fn next(&mut self) -> Option<Json<'a>> {
        let mut start = self.rest.start;
        let is_between = |c: u8| c.is_ascii_whitespace() || c == b',' || c == b':';
        while self.rest.byte(start).is_some_and(is_between) {
            start += 1;
        }
        let end = self.rest.value_end(start)?;
        self.rest.start = end;
        Some(Json(Span { start, end, ..self.rest }))
    }
}

/// A string as it is in the message: without the quotes, but with the escapes.
#[derive(Clone, Copy)]
pub struct Str<'a>(Span<'a>);

impl Str<'_> {
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0.start == self.0.end
    }

    pub fn chars(self) -> impl Iterator<Item = char> {
        let mut rest = self.0;
        core::iter::from_fn(move || {
            let start = rest.start;
            let byte = |at: usize| rest.byte(start + at);
            let (c, len) = match byte(0)? {
                b'\\' => unescape(byte),
                ascii @ ..0x80 => (ascii.into(), 1),
                _ => utf8(byte),
            };
            rest.start += len;
            Some(c)
        })
    }
}

impl PartialEq<str> for Str<'_> {
    /// Most differ in the first byte.
    fn eq(&self, other: &str) -> bool {
        let mut at = self.0.start;
        for want in other.bytes() {
            match self.0.byte(at) {
                Some(b'\\') => return self.chars().eq(other.chars()),
                Some(byte) if byte == want => at += 1,
                _ => return false,
            }
        }
        at == self.0.end
    }
}

impl PartialEq<&str> for Str<'_> {
    fn eq(&self, other: &&str) -> bool {
        *self == **other
    }
}

impl Display for Str<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.chars().try_for_each(|c| f.write_char(c))
    }
}

/// The character at the start, and how long it is. `byte` returns the bytes from there.
fn utf8(byte: impl Fn(usize) -> Option<u8>) -> (char, usize) {
    let mut bytes = [0; 4];
    for len in 1..=bytes.len() {
        let Some(next) = byte(len - 1) else {
            break;
        };
        bytes[len - 1] = next;
        if let Some(c) = core::str::from_utf8(&bytes[..len]).ok().and_then(|c| c.chars().next()) {
            return (c, len);
        }
    }
    (char::REPLACEMENT_CHARACTER, 1)
}

/// The longest escape: two halves of a character.
const MAX_ESCAPE: usize = 12;

/// The character that the escape at the start stands for, and how long the escape is. In UTF-8 the
/// character is never longer, unless the escape is damaged. `byte` returns the bytes from there.
fn unescape(byte: impl Fn(usize) -> Option<u8>) -> (char, usize) {
    let unit = |at: usize| {
        let is_unit = byte(at)? == b'\\' && byte(at + 1)? == b'u';
        let digit = |unit: u16, at| {
            let digit = char::from(byte(at)?).to_digit(16)?;
            Some(unit << 4 | u16::try_from(digit).ok()?)
        };
        (at + 2..at + 6).try_fold(0, digit).filter(|_| is_unit)
    };
    let simple = match byte(1) {
        Some(b'n') => '\n',
        Some(b'r') => '\r',
        Some(b't') => '\t',
        Some(b'b') => '\u{8}',
        Some(b'f') => '\u{c}',
        Some(b'u') => {
            let units = [unit(0), unit(6)].into_iter().map_while(|unit| unit);
            return match char::decode_utf16(units).next() {
                Some(Ok(c)) => (c, c.len_utf16() * 6),
                // Half of a pair, or no digits.
                _ => (char::REPLACEMENT_CHARACTER, 6),
            };
        }
        Some(byte) if byte.is_ascii() => byte.into(),
        _ => return (char::REPLACEMENT_CHARACTER, 1),
    };
    (simple, 2)
}

/// An object to write. It is only text once it is written.
#[derive(Clone, Copy)]
pub struct Object<T = ()>(T);

/// The members of an [`Object`].
pub trait Members: Clone {
    /// Writes them, with commas between them. Returns whether there are any.
    ///
    /// # Errors
    /// If `f` has one.
    fn write(&self, f: &mut fmt::Formatter<'_>) -> Result<bool, fmt::Error>;
}

impl Members for () {
    fn write(&self, _: &mut fmt::Formatter<'_>) -> Result<bool, fmt::Error> {
        Ok(false)
    }
}

/// Those before, a key and its value, if it has one.
impl<T: Members, V: Display + Clone> Members for (T, &str, Option<V>) {
    fn write(&self, f: &mut fmt::Formatter<'_>) -> Result<bool, fmt::Error> {
        let (before, key, value) = self;
        let is_any = before.write(f)?;
        let Some(value) = value else {
            return Ok(is_any);
        };
        write!(f, "{}\"{key}\":{value}", if is_any { "," } else { "" })?;
        Ok(true)
    }
}

impl Object {
    #[must_use]
    pub const fn new() -> Self {
        Self(())
    }
}

impl Default for Object {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Members> Object<T> {
    /// Adds a member. `value` has to be JSON: a number, a `bool`, or one of the types here.
    pub fn with<V: Display>(self, key: &str, value: V) -> Object<(T, &str, Option<V>)> {
        self.maybe(key, Some(value))
    }

    /// The same, if there is a value.
    pub fn maybe<V: Display>(self, key: &str, value: Option<V>) -> Object<(T, &str, Option<V>)> {
        Object((self.0, key, value))
    }

    pub fn text<'a>(
        self,
        key: &'a str,
        text: &'a str,
    ) -> Object<(T, &'a str, Option<Quoted<&'a str>>)> {
        self.with(key, Quoted(Some(text)))
    }
}

impl<T: Members> Display for Object<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_char('{')?;
        self.0.write(f)?;
        f.write_char('}')
    }
}

/// An array to write.
#[derive(Clone)]
pub struct Array<I>(pub I);

impl<I: Iterator<Item: Display> + Clone> Display for Array<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_char('[')?;
        for (i, item) in self.0.clone().enumerate() {
            write!(f, "{}{item}", if i > 0 { "," } else { "" })?;
        }
        f.write_char(']')
    }
}

/// A string to write into JSON, or `null`.
#[derive(Clone, Copy)]
pub struct Quoted<T>(pub Option<T>);

impl<T: Display> Display for Quoted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        struct Escaped<'a, 'f>(&'a mut fmt::Formatter<'f>);

        impl Write for Escaped<'_, '_> {
            fn write_str(&mut self, text: &str) -> fmt::Result {
                for c in text.chars() {
                    match c {
                        '"' | '\\' => write!(self.0, "\\{c}")?,
                        '\0'..' ' => write!(self.0, "\\u{:04x}", u32::from(c))?,
                        _ => self.0.write_char(c)?,
                    }
                }
                Ok(())
            }
        }

        let Some(text) = &self.0 else {
            return f.write_str("null");
        };
        f.write_char('"')?;
        write!(Escaped(f), "{text}")?;
        f.write_char('"')
    }
}

/// A long string of a message in the PSRAM.
pub struct LongText<'a> {
    psram: &'a mut dyn PsramStore,
    /// What is left of it there.
    range: Range<usize>,
}

impl LongText<'_> {
    /// Reads the next part into `buf`, which has to be longer than an escape. Returns `None` at the
    /// end.
    pub fn next<'b>(&mut self, buf: &'b mut [u8]) -> Option<&'b [u8]> {
        let len = buf.len().min(self.range.len());
        if len == 0 || !self.psram.read(self.range.start, &mut buf[..len]) {
            return None;
        }
        // An escape that may be cut off is for the next part.
        let whole = if len < self.range.len() { len + 1 - MAX_ESCAPE } else { len };
        let (mut from, mut to) = (0, 0);
        while from < whole {
            if buf[from] == b'\\' {
                let (c, escape) = unescape(|at| buf[..len].get(from + at).copied());
                // Only a damaged one is shorter than its character.
                let c = if c.len_utf8() > escape.min(len - from) { '?' } else { c };
                let mut utf8 = [0; 4];
                let utf8 = c.encode_utf8(&mut utf8).as_bytes();
                from += escape;
                buf[to..to + utf8.len()].copy_from_slice(utf8);
                to += utf8.len();
            } else {
                buf[to] = buf[from];
                from += 1;
                to += 1;
            }
        }
        self.range.start = (self.range.start + from).min(self.range.end);
        Some(&buf[..to])
    }

    /// How long what is left is, without the escapes.
    pub fn count(&mut self) -> usize {
        let all = self.range.clone();
        let mut buf = [0; 128];
        let mut count = 0;
        while let Some(part) = self.next(&mut buf) {
            count += part.len();
        }
        self.range = all;
        count
    }

    /// To put it somewhere else there.
    pub fn psram(&mut self) -> &mut dyn PsramStore {
        self.psram
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use super::*;
    use pico_term_vt::{Test, test_list};
    use serde_json::json;

    pub const TESTS: &[Test] = &test_list![
        members_and_elements_are_found,
        strings_are_unescaped,
        damaged_json_is_safe,
        what_is_written_is_json,
    ];

    struct Memory(Vec<u8>);

    impl PsramStore for Memory {
        fn capacity(&self) -> usize {
            self.0.len()
        }

        fn read(&mut self, addr: usize, dst: &mut [u8]) -> bool {
            self.0.get(addr..addr + dst.len()).map(|bytes| dst.copy_from_slice(bytes)).is_some()
        }

        fn write(&mut self, _addr: usize, _src: &[u8]) -> bool {
            false
        }
    }

    /// The string that `find` finds in a message in the PSRAM, read into a buffer of this size.
    fn long_text(
        message: &[u8],
        buf: usize,
        find: impl FnOnce(Json<'_>) -> Option<Str<'_>>,
    ) -> Option<Vec<u8>> {
        // With something else around it.
        let mut memory = Memory([b"1 \"", message, b"\" 1"].concat());
        let range = 3..3 + message.len();
        let mut text = Reader::new(&mut memory, range).into_text(find)?;
        let count = text.count();
        let (mut buf, mut all) = (alloc::vec![0; buf], Vec::new());
        while let Some(part) = text.next(&mut buf) {
            all.extend_from_slice(part);
        }
        assert_eq!(all.len(), count);
        Some(all)
    }

    fn members_and_elements_are_found() {
        let text = br#" {"a" : [1, "x]", {"b\"": null}, []], "n":{ "a":18446744073709551615 },"t":true } "#;
        let json = Json::parse(text).unwrap();
        let items: Vec<_> =
            json.get("a").unwrap().items().map(|item| format!("{item:?}")).collect();
        assert_eq!(items, ["1", r#"\"x]\""#, r#"{\"b\\\"\": null}"#, "[]"]);
        assert!(json.get("a").unwrap().items().nth(2).unwrap().get("b\"").unwrap().is_null());
        assert_eq!(json.get("n").unwrap().get("a").unwrap().as_u64(), Some(u64::MAX));
        assert_eq!(json.get("t").unwrap().as_u64(), None);
        // Of another kind, or not there.
        assert_eq!(json.get("x"), None);
        assert_eq!(json.get("a").unwrap().get("x"), None);
        assert_eq!(json.items().count(), 0);
        assert!(json.get("a").unwrap().as_str().is_none());
    }

    fn strings_are_unescaped() {
        let all: String = (0..0x300).chain(0xffd0..0x10020).filter_map(char::from_u32).collect();
        for text in ["", "abc", "\\", "\"\\\"", "源码 😀\r\n\t\u{8}\u{c}/\u{1b}[0m", &all] {
            let message = json!({"other": 1, "text": text}).to_string();
            let find = |json: Json<'_>| json.get("text")?.as_str().map(|text| text.to_string());
            assert_eq!(find(Json::parse(message.as_bytes()).unwrap()).unwrap(), text);
            for buf in [MAX_ESCAPE, 13, 100, 5000] {
                let taken = long_text(message.as_bytes(), buf, |json| json.get("text")?.as_str());
                assert!(taken.unwrap() == text.as_bytes(), "{buf}");
            }
            let written: String = serde_json::from_str(&format!("{}", Quoted(Some(text)))).unwrap();
            assert_eq!(written, text);
        }
        for (raw, text) in [
            (r#""\u0041\u00e9\uD83D\uDE00\/""#, "Aé😀/"),
            (r#""\ud83dx\ude00""#, "\u{fffd}x\u{fffd}"),
            (r#""\ud83d\u0041""#, "\u{fffd}A"),
        ] {
            assert_eq!(Json::parse(raw.as_bytes()).unwrap().as_str().unwrap().to_string(), text);
            let taken = long_text(raw.as_bytes(), MAX_ESCAPE, |json| json.as_str()).unwrap();
            assert_eq!(taken, text.as_bytes());
        }
    }

    fn what_is_written_is_json() {
        assert_eq!(Object::new().to_string(), "{}");
        let inner = Object::new().text("a", "\"").with("b", Quoted(None::<&str>));
        let outer = Object::new()
            .with("numbers", Array([1, 2].iter()))
            .with("none", Array([0; 0].iter()))
            .with("texts", Array(["x", "y"].iter().map(|text| Quoted(Some(*text)))))
            .with("inner", inner)
            .with("yes", true);
        let want = json!({
            "numbers": [1, 2], "none": [], "texts": ["x", "y"], "inner": {"a": "\"", "b": null}, "yes": true,
        });
        assert_eq!(serde_json::from_str::<serde_json::Value>(&outer.to_string()).unwrap(), want);
    }

    /// Cut anywhere, or with another byte anywhere, it is not read as more than there is.
    fn damaged_json_is_safe() {
        fn read(message: &[u8]) {
            let Some(json) = Json::parse(message) else {
                return;
            };
            let _ =
                json.get("a").map(|a| a.items().map(|item| item.0.bytes().count()).sum::<usize>());
            let _ = json.get("s").and_then(Json::as_str).map(|text| text.to_string());
            let mut memory = Memory(message.to_vec());
            assert_eq!(Reader::new(&mut memory, 0..message.len()).json(), json);
            let _ = long_text(message, MAX_ESCAPE, |json| json.get("s")?.as_str());
        }
        let message =
            r#"{"a":[1,{"b":[]},"é"],"s":"x\u00e9\ud83d\ude00\\é","n":-1.5e3}"#.as_bytes();
        for end in 0..message.len() {
            assert_eq!(Json::parse(&message[..end]), None);
            for byte in *b"\"\\{}[]:,u0 \xc3\xff" {
                let mut damaged = message.to_vec();
                damaged[end] = byte;
                read(&damaged);
            }
        }
        read(message);
    }
}
