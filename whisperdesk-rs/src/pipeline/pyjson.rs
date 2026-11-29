//! Serialização JSON idêntica ao `json.dumps` do Python (separadores ", " e ": ", ensure_ascii).
//! Necessária para que o id dos jobs seja o mesmo da versão Python (o journal é compartilhado).

use serde_json::Value;

fn escape(s: &str, ascii: bool, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (ascii && (c as u32) > 0x7e) => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{:04x}", u));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn float_repr(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if f == 0.0 {
        return if f.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    // repr() do Python: dígitos mínimos; notação científica se o expoente for < -4 ou >= 16.
    let sci = format!("{:e}", f); // ex.: "1.5e16", "-1e-5"
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if (-4..16).contains(&exp) {
        let s = format!("{}", f);
        return if s.contains('.') { s } else { format!("{s}.0") };
    }
    let sign = if exp < 0 { '-' } else { '+' };
    format!("{mant}e{sign}{:02}", exp.abs())
}

/// `json.dumps(v, sort_keys=sort_keys)` (ensure_ascii=True).
pub fn dumps(v: &Value, sort_keys: bool) -> String {
    let mut out = String::new();
    write(v, sort_keys, true, &mut out);
    out
}

/// `json.dumps(v, ensure_ascii=False)`.
pub fn dumps_unicode(v: &Value) -> String {
    let mut out = String::new();
    write(v, false, false, &mut out);
    out
}

fn write(v: &Value, sort_keys: bool, ascii: bool, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                out.push_str(&n.to_string());
            } else if let Some(f) = n.as_f64() {
                out.push_str(&float_repr(f));
            }
        }
        Value::String(s) => escape(s, ascii, out),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write(x, sort_keys, ascii, out);
            }
            out.push(']');
        }
        Value::Object(m) => {
            out.push('{');
            let mut keys: Vec<&String> = m.keys().collect();
            if sort_keys {
                keys.sort();
            }
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                escape(k, ascii, out);
                out.push_str(": ");
                write(&m[*k], sort_keys, ascii, out);
            }
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_python() {
        let v = json!({"b": 1, "a": [true, null, 0.0, "ç"]});
        assert_eq!(dumps(&v, true), r#"{"a": [true, null, 0.0, "\u00e7"], "b": 1}"#);
        assert_eq!(dumps(&json!(["\u{7f}"]), false), r#"["\u007f"]"#);
        assert_eq!(dumps_unicode(&json!(["ç"])), r#"["ç"]"#);
        let cases = [
            (0.1, "0.1"),
            (1e16, "1e+16"),
            (1.5e16, "1.5e+16"),
            (1e-5, "1e-05"),
            (0.0001, "0.0001"),
            (123456789.0, "123456789.0"),
            (-2.5e-7, "-2.5e-07"),
            (1e100, "1e+100"),
        ];
        for (f, py) in cases {
            assert_eq!(float_repr(f), py);
        }
    }
}
