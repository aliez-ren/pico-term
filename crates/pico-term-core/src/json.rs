//! Reads JSON where it is, without memory for what is in it: what a server sends can be anything, and
//! only little of it matters. To write some, there is [`Object`].

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::{self, Display, Write};
use core::ops::Range;

/// A value in a message. What is wrong in it is only found where it is read, and then missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Json<'a>(&'a str);

impl<'a> Json<'a> {
    pub const NULL: Self = Json("null");

    /// `None` if it is not a single value.
    #[must_use]
    pub fn parse(message: &'a [u8]) -> Option<Self> {
        let text = core::str::from_utf8(message).ok()?.trim_ascii();
        (value_len(text.as_bytes())? == text.len()).then_some(Self(text))
    }

    #[must_use]
    pub fn is_null(self) -> bool {
        self == Self::NULL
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
        self.0 == "true"
    }

    #[must_use]
    pub fn as_str(self) -> Option<Str<'a>> {
        Some(Str(self.0.strip_prefix('"')?.strip_suffix('"')?))
    }

    #[must_use]
    pub fn as_u64(self) -> Option<u64> {
        self.0.parse().ok()
    }
}

/// The string at `key` of an object.
pub(crate) fn str_at<'a>(value: Json<'a>, key: &str) -> Option<Str<'a>> {
    value.get(key)?.as_str()
}

/// The same, or an empty one.
pub(crate) fn string_at(value: Json<'_>, key: &str) -> String {
    str_at(value, key).map_or_default(|text| text.to_string())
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
    rest: &'a str,
}

impl<'a> Parts<'a> {
    /// None if `json` does not start with `open`.
    fn of(json: Json<'a>, open: u8) -> Self {
        let inside = json.0.as_bytes().first() == Some(&open);
        Self { rest: if inside { &json.0[1..] } else { "" } }
    }
}

impl<'a> Iterator for Parts<'a> {
    type Item = Json<'a>;

    fn next(&mut self) -> Option<Json<'a>> {
        let between = |c: char| c.is_ascii_whitespace() || c == ',' || c == ':';
        let rest = self.rest.trim_start_matches(between);
        let (value, rest) = rest.split_at_checked(value_len(rest.as_bytes())?)?;
        self.rest = rest;
        Some(Json(value))
    }
}

/// How long the value at the start is, or `None` if there is no whole one.
fn value_len(text: &[u8]) -> Option<usize> {
    let mut depth = 0_usize;
    let mut at = 0;
    loop {
        match text.get(at)? {
            b'"' => at += string_len(&text[at..])?,
            b'{' | b'[' => {
                depth += 1;
                at += 1;
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                at += 1;
            }
            _ if depth > 0 => at += 1,
            _ => {
                let ends = |byte: &u8| b",:]}\"[{ \t\r\n".contains(byte);
                let len = text.iter().position(ends).unwrap_or(text.len());
                return (len > 0).then_some(len);
            }
        }
        if depth == 0 {
            return Some(at);
        }
    }
}

/// With its quotes.
fn string_len(text: &[u8]) -> Option<usize> {
    let mut at = 1;
    loop {
        match text.get(at)? {
            b'"' => return Some(at + 1),
            b'\\' => at += 2,
            _ => at += 1,
        }
    }
}

/// A string as it is in the message: without the quotes, but with the escapes.
#[derive(Debug, Clone, Copy)]
pub struct Str<'a>(&'a str);

impl Str<'_> {
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    pub fn chars(self) -> impl Iterator<Item = char> {
        let mut rest = self.0;
        core::iter::from_fn(move || {
            let first = rest.chars().next()?;
            let (c, len) =
                if first == '\\' { unescape(rest.as_bytes()) } else { (first, first.len_utf8()) };
            rest = rest.get(len..).unwrap_or_default();
            Some(c)
        })
    }

    /// Where it is in `message`, which it is from.
    fn range_in(self, message: &[u8]) -> Range<usize> {
        let start = self.0.as_ptr() as usize - message.as_ptr() as usize;
        start..start + self.0.len()
    }
}

impl PartialEq<str> for Str<'_> {
    fn eq(&self, other: &str) -> bool {
        self.chars().eq(other.chars())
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

/// The character that the escape at the start stands for, and how long the escape is. In UTF-8 the
/// character is never longer.
fn unescape(text: &[u8]) -> (char, usize) {
    let unit = |at: usize| {
        let digits = core::str::from_utf8(text.get(at..at + 6)?.strip_prefix(b"\\u")?).ok()?;
        u16::from_str_radix(digits, 16).ok()
    };
    let simple = match text.get(1) {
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
        Some(&byte) if byte.is_ascii() => byte.into(),
        _ => return (char::REPLACEMENT_CHARACTER, 3),
    };
    (simple, 2)
}

/// An object to write. It has all but the last brace.
pub struct Object(String);

impl Object {
    #[must_use]
    pub const fn new() -> Self {
        Self(String::new())
    }

    /// Adds a member. `value` has to be JSON: a number, a `bool`, or one of the types here.
    #[must_use]
    pub fn with(mut self, key: &str, value: impl Display) -> Self {
        let before = if self.0.is_empty() { '{' } else { ',' };
        // It only fails if `value` does.
        let _ = write!(self.0, "{before}\"{key}\":{value}");
        self
    }

    #[must_use]
    pub fn text(self, key: &str, text: &str) -> Self {
        self.with(key, Quoted(Some(text)))
    }

    #[must_use]
    pub fn end(mut self) -> String {
        self.0 += if self.0.is_empty() { "{}" } else { "}" };
        self.0
    }
}

impl Default for Object {
    fn default() -> Self {
        Self::new()
    }
}

impl Display for Object {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)?;
        f.write_str(if self.0.is_empty() { "{}" } else { "}" })
    }
}

/// An array to write.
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
pub struct Quoted<'a>(pub Option<&'a str>);

impl Display for Quoted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some(text) = self.0 else {
            return f.write_str("null");
        };
        f.write_char('"')?;
        for c in text.chars() {
            match c {
                '"' | '\\' => write!(f, "\\{c}")?,
                '\0'..' ' => write!(f, "\\u{:04x}", u32::from(c))?,
                _ => f.write_char(c)?,
            }
        }
        f.write_char('"')
    }
}

/// A long string from a message, in the memory of that message.
pub struct Text {
    message: Vec<u8>,
    range: Range<usize>,
}

impl Text {
    /// The string that `find` finds in the message.
    pub fn take(
        mut message: Vec<u8>,
        find: impl FnOnce(Json<'_>) -> Option<Str<'_>>,
    ) -> Option<Self> {
        let Range { start, end } = find(Json::parse(&message)?)?.range_in(&message);
        let (mut from, mut to) = (start, start);
        while from < end {
            if message[from] == b'\\' {
                let (c, len) = unescape(&message[from..end]);
                let mut utf8 = [0; 4];
                let utf8 = c.encode_utf8(&mut utf8).as_bytes();
                message[to..to + utf8.len()].copy_from_slice(utf8);
                from += len;
                to += utf8.len();
            } else {
                message[to] = message[from];
                from += 1;
                to += 1;
            }
        }
        Some(Self { message, range: start..to })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.message[self.range.clone()]).unwrap_or_default()
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::format;

    use super::*;
    use pico_term_vt::{Test, test_list};
    use serde_json::json;

    pub const TESTS: &[Test] = &test_list![
        members_and_elements_are_found,
        strings_are_unescaped,
        damaged_json_is_safe,
        what_is_written_is_json,
    ];

    fn members_and_elements_are_found() {
        let text = br#" {"a" : [1, "x]", {"b\"": null}, []], "n":{ "a":18446744073709551615 },"t":true } "#;
        let json = Json::parse(text).unwrap();
        let items: Vec<_> = json.get("a").unwrap().items().map(|item| item.0).collect();
        assert_eq!(items, ["1", "\"x]\"", "{\"b\\\"\": null}", "[]"]);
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
            let taken = Text::take(message.into_bytes(), |json| json.get("text")?.as_str());
            assert_eq!(taken.unwrap().as_str(), text);
            let written: String = serde_json::from_str(&format!("{}", Quoted(Some(text)))).unwrap();
            assert_eq!(written, text);
        }
        for (raw, text) in [
            (r#""\u0041\u00e9\uD83D\uDE00\/""#, "Aé😀/"),
            (r#""\ud83dx\ude00""#, "\u{fffd}x\u{fffd}"),
            (r#""\ud83d\u0041""#, "\u{fffd}A"),
        ] {
            assert_eq!(Json::parse(raw.as_bytes()).unwrap().as_str().unwrap().to_string(), text);
            let taken = Text::take(raw.as_bytes().to_vec(), |json| json.as_str()).unwrap();
            assert_eq!(taken.as_str(), text);
        }
    }

    fn what_is_written_is_json() {
        assert_eq!((Object::new().end(), Object::new().to_string()), ("{}".into(), "{}".into()));
        let inner = Object::new().text("a", "\"").with("b", Quoted(None));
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
        assert_eq!(outer.to_string(), outer.end());
    }

    /// Cut anywhere, or with another byte anywhere, it is not read as more than there is.
    fn damaged_json_is_safe() {
        fn read(message: &[u8]) {
            let Some(json) = Json::parse(message) else {
                return;
            };
            let _ = json.get("a").map(|a| a.items().map(|item| item.0.len()).sum::<usize>());
            let _ = json.get("s").and_then(Json::as_str).map(|text| text.to_string());
            let _ = Text::take(message.to_vec(), |json| json.get("s")?.as_str())
                .map(|text| text.as_str().len());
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
