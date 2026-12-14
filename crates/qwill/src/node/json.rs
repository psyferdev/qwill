//! Just enough JSON to talk to the front end: we only ever *write* it.
//!
//! Dev notes:
//! - Requests carry their inputs in the query string (see `http.rs`), so the
//!   node never has to parse JSON. That is why there is no parser here and no
//!   dependency on one.
//! - **Big numbers are strings.** Balances are `u128` and the web page uses
//!   JavaScript numbers, which are only exact up to 2^53. Anything that can
//!   grow large goes through `big`; small counters use `num`.

/// A JSON object being written, one key at a time.
///
/// ```text
/// Obj::new().str("name", "alice").num("slot", 7).finish()  // {"name":"alice","slot":7}
/// ```
pub struct Obj {
    out: String,
    first: bool,
}

impl Obj {
    pub fn new() -> Self {
        Self {
            out: String::from("{"),
            first: true,
        }
    }

    fn key(mut self, key: &str) -> Self {
        if !self.first {
            self.out.push(',');
        }
        self.first = false;
        self.out.push_str(&quote(key));
        self.out.push(':');
        self
    }

    pub fn str(mut self, key: &str, value: &str) -> Self {
        self = self.key(key);
        self.out.push_str(&quote(value));
        self
    }

    pub fn num(mut self, key: &str, value: u64) -> Self {
        self = self.key(key);
        self.out.push_str(&value.to_string());
        self
    }

    /// A number that may not fit in a JavaScript number: written as a string.
    pub fn big(self, key: &str, value: u128) -> Self {
        self.str(key, &value.to_string())
    }

    pub fn flag(mut self, key: &str, value: bool) -> Self {
        self = self.key(key);
        self.out.push_str(if value { "true" } else { "false" });
        self
    }

    /// Adds something that is already JSON (an object or array).
    pub fn raw(mut self, key: &str, json: &str) -> Self {
        self = self.key(key);
        self.out.push_str(json);
        self
    }

    pub fn finish(mut self) -> String {
        self.out.push('}');
        self.out
    }
}

/// `[a,b,c]` from items that are already JSON.
pub fn array<I: IntoIterator<Item = String>>(items: I) -> String {
    let items: Vec<String> = items.into_iter().collect();
    format!("[{}]", items.join(","))
}

/// A JSON string, with quotes and escapes.
pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_and_arrays_nest() {
        let inner = Obj::new().num("a", 1).finish();
        let json = Obj::new()
            .str("name", "x")
            .raw("items", &array([inner.clone(), inner]))
            .flag("ok", true)
            .finish();
        assert_eq!(json, r#"{"name":"x","items":[{"a":1},{"a":1}],"ok":true}"#);
    }

    #[test]
    fn strings_are_escaped() {
        assert_eq!(quote("a\"b\\c\nd\u{1}"), r#""a\"b\\c\nd\u0001""#);
    }

    #[test]
    fn big_numbers_are_strings() {
        let json = Obj::new().big("n", u128::MAX).finish();
        assert_eq!(json, r#"{"n":"340282366920938463463374607431768211455"}"#);
    }

    #[test]
    fn an_empty_array_is_valid() {
        assert_eq!(array(Vec::<String>::new()), "[]");
    }
}
