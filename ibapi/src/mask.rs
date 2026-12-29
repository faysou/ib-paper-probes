//! Keeps the paper account code and the TWS user name out of everything printed or logged.

use std::sync::OnceLock;

pub const MASK: &str = "DU***";

/// Every spelling of the account code to replace: plain, decimal bytes, hex.
static SPELLINGS: OnceLock<Vec<String>> = OnceLock::new();

/// Registers the account code; call it before the first connection.
pub fn init(account: &str) {
    let _ = SPELLINGS.set(spellings(account));
}

fn spellings(account: &str) -> Vec<String> {
    let bytes = account.as_bytes();
    let join = |render: fn(&u8) -> String, separator: &str| {
        bytes.iter().map(render).collect::<Vec<_>>().join(separator)
    };
    let decimal = |b: &u8| b.to_string();
    let lower = |b: &u8| format!("{b:02x}");
    let upper = |b: &u8| format!("{b:02X}");
    let mut spellings = vec![account.to_string()];
    for separator in [", ", ",", " "] {
        spellings.extend([
            join(decimal, separator),
            join(lower, separator),
            join(upper, separator),
        ]);
    }
    spellings.extend([join(lower, ""), join(upper, "")]);
    spellings
}

/// `text` with the account code, anything shaped like a paper account code, and the value of
/// any `submitter` field replaced.
pub fn mask(text: &str) -> String {
    let mut text = text.to_string();
    for spelling in SPELLINGS.get().into_iter().flatten() {
        text = text.replace(spelling, MASK);
    }
    mask_submitter(&mask_codes(&text))
}

/// Masks every `DU` followed by three or more digits.
fn mask_codes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("DU") {
        let after = &rest[at + 2..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        out.push_str(&rest[..at]);
        if digits >= 3 {
            out.push_str(MASK);
            rest = &after[digits..];
        } else {
            out.push_str("DU");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Masks the quoted value after `submitter:` or `submitter=`, as `Debug` output and library
/// records write it.
fn mask_submitter(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("submitter") {
        let (head, tail) = rest.split_at(at + "submitter".len());
        out.push_str(head);
        let value = tail.trim_start_matches(['"', ':', '=', ' ']);
        let prefix = &tail[..tail.len() - value.len()];
        let quoted = prefix.ends_with('"');
        let end = if quoted {
            value.find('"')
        } else {
            value.find([',', ' ', '}', ')'])
        }
        .unwrap_or(value.len());
        out.push_str(prefix);
        if end > 0 && prefix.contains([':', '=']) {
            out.push_str("***");
            rest = &value[end..];
        } else {
            rest = value;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_codes_shaped_like_a_paper_account() {
        // Built at run time so that no source file holds a code-shaped string.
        let text = format!("account DU{} and DU{}.", "1234567", "7654321");
        assert_eq!(mask_codes(&text), "account DU*** and DU***.");
        let short = format!("DU{} stays, DUX too, é DU", 12);
        assert_eq!(mask_codes(&short), short);
    }

    #[test]
    fn covers_byte_and_hex_spellings() {
        let found = spellings("AB1");
        for spelling in [
            "AB1",
            "65, 66, 49",
            "65,66,49",
            "41 42 31",
            "414231",
            "41, 42, 31",
        ] {
            assert!(found.iter().any(|s| s == spelling), "{spelling}");
        }
    }

    #[test]
    fn masks_the_submitter_value() {
        assert_eq!(
            mask_submitter(r#"Order { submitter: "someone", id: 1 }"#),
            r#"Order { submitter: "***", id: 1 }"#
        );
        assert_eq!(mask_submitter("submitter=someone, x"), "submitter=***, x");
        assert_eq!(mask_submitter(r#"submitter: """#), r#"submitter: """#);
        assert_eq!(mask_submitter("no submitter here"), "no submitter here");
    }
}
