//! A minimal JSON writer.
//!
//! No new dependency for the sake of emitting braces. `serde_json` is not in
//! `client/Cargo.toml` and that file belongs to someone else; the schema below
//! is small and fixed, so ~150 lines of writer is cheaper than a request to
//! change a file three other agents are working in.
//!
//! The one thing it does not do is guess. Floats are emitted with enough digits
//! to round-trip, and `null` is available and used for measurements that were
//! not taken - a missing number and a zero are different facts and the output
//! has to be able to say which is which.

use std::fmt::Write as _;

#[derive(Clone, Debug)]
pub enum J {
    Null,
    Bool(bool),
    Num(f64),
    /// An integer, so a frame count does not come out as `900.0`.
    Int(i64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    pub fn s(v: impl Into<String>) -> J {
        J::Str(v.into())
    }
    pub fn obj(fields: Vec<(&str, J)>) -> J {
        J::Obj(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }
    pub fn opt(v: Option<f64>) -> J {
        match v {
            Some(x) => J::Num(x),
            None => J::Null,
        }
    }
    pub fn opt_i(v: Option<i64>) -> J {
        match v {
            Some(x) => J::Int(x),
            None => J::Null,
        }
    }
    pub fn opt_s(v: Option<&str>) -> J {
        match v {
            Some(x) => J::Str(x.to_string()),
            None => J::Null,
        }
    }
    #[allow(dead_code)]
    pub fn opt_usize(v: Option<usize>) -> J {
        match v {
            Some(x) => J::Int(x as i64),
            None => J::Null,
        }
    }
    pub fn arr_f64(v: &[f64]) -> J {
        J::Arr(v.iter().map(|x| J::Num(*x)).collect())
    }
    #[allow(dead_code)]
    pub fn arr_i(v: &[usize]) -> J {
        J::Arr(v.iter().map(|x| J::Int(*x as i64)).collect())
    }
    pub fn arr_s<S: AsRef<str>>(v: &[S]) -> J {
        J::Arr(v.iter().map(|x| J::Str(x.as_ref().to_string())).collect())
    }

    /// Round-trippable, and never renders `NaN` as a bare token (which is not
    /// valid JSON and which a naive diff would silently misread as "no value").
    pub fn num(x: f64) -> J {
        if x.is_finite() {
            J::Num(x)
        } else {
            J::Null
        }
    }

    pub fn to_pretty(&self) -> String {
        let mut s = String::new();
        self.write(&mut s, 0);
        s.push('\n');
        s
    }

    fn write(&self, out: &mut String, indent: usize) {
        let pad = "  ".repeat(indent);
        let pad1 = "  ".repeat(indent + 1);
        match self {
            J::Null => out.push_str("null"),
            J::Bool(b) => {
                let _ = write!(out, "{b}");
            }
            J::Int(i) => {
                let _ = write!(out, "{i}");
            }
            J::Num(x) => {
                if !x.is_finite() {
                    out.push_str("null");
                } else if *x == x.trunc() && x.abs() < 1e15 {
                    // Keep it a float, so `1.0` and `1` do not change type
                    // between runs and break a strict comparison.
                    let _ = write!(out, "{:.1}", x);
                } else {
                    let _ = write!(out, "{}", x);
                }
            }
            J::Str(s) => escape(s, out),
            J::Arr(a) => {
                if a.is_empty() {
                    out.push_str("[]");
                    return;
                }
                // Arrays of plain numbers stay on one line. The window arrays
                // in sustained mode are long, and one object per line for 120
                // of them is a diff nobody reads.
                let flat = a.len() <= 16
                    && a.iter().all(|v| matches!(v, J::Num(_) | J::Int(_) | J::Bool(_) | J::Null));
                if flat {
                    out.push('[');
                    for (i, v) in a.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        v.write(out, indent);
                    }
                    out.push(']');
                    return;
                }
                out.push_str("[\n");
                for (i, v) in a.iter().enumerate() {
                    out.push_str(&pad1);
                    v.write(out, indent + 1);
                    if i + 1 < a.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&pad);
                out.push(']');
            }
            J::Obj(o) => {
                if o.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push_str("{\n");
                for (i, (k, v)) in o.iter().enumerate() {
                    out.push_str(&pad1);
                    escape(k, out);
                    out.push_str(": ");
                    v.write(out, indent + 1);
                    if i + 1 < o.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&pad);
                out.push('}');
            }
        }
    }
}

fn escape(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_keep_their_type_across_runs() {
        let s = J::Num(1.0).to_pretty();
        assert!(s.contains("1.0"), "{s}");
        assert!(J::Int(1).to_pretty().contains('1'));
        assert!(J::Int(1).to_pretty().contains("1\n"));
    }

    #[test]
    fn non_finite_is_null_not_a_bare_token() {
        // NaN and inf are not JSON. Emitting them bare produces a file that no
        // parser accepts, and a diff tool that then reports "no change".
        let s = J::num(f64::NAN).to_pretty();
        assert_eq!(s.trim(), "null");
        let s = J::num(f64::INFINITY).to_pretty();
        assert_eq!(s.trim(), "null");
    }

    #[test]
    fn strings_are_escaped() {
        let s = J::s("a\"b\\c\nd\te").to_pretty();
        assert_eq!(s.trim(), "\"a\\\"b\\\\c\\nd\\te\"");
    }

    #[test]
    fn short_number_arrays_stay_on_one_line() {
        let s = J::Arr((0..5).map(|i| J::Num(i as f64)).collect()).to_pretty();
        assert_eq!(s.lines().count(), 1, "{s}");
    }

    #[test]
    fn long_arrays_go_multiline() {
        let s = J::Arr((0..40).map(|i| J::Num(i as f64)).collect()).to_pretty();
        assert!(s.lines().count() > 1, "{s}");
    }

    #[test]
    fn the_document_parses_as_balanced_json() {
        let doc = J::obj(vec![
            ("a", J::Arr(vec![J::Num(1.5), J::Null, J::Bool(true)])),
            ("b", J::obj(vec![("c", J::s("x"))])),
            ("d", J::Arr(vec![])),
        ]);
        let s = doc.to_pretty();
        let mut depth = 0i32;
        let mut in_str = false;
        let mut esc = false;
        for ch in s.chars() {
            if in_str {
                if esc {
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    in_str = false;
                }
                continue;
            }
            match ch {
                '"' => in_str = true,
                '{' | '[' => depth += 1,
                '}' | ']' => depth -= 1,
                _ => {}
            }
            assert!(depth >= 0, "unbalanced closing brace in {s}");
        }
        assert_eq!(depth, 0, "unbalanced braces in {s}");
    }
}
