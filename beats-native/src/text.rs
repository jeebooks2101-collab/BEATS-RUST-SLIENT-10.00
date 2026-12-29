//! Text sanitization helpers for metadata display.
//!
//! Specifically fixes HTML entities embedded in some audio tags (for example
//! rendering `"D&#039;Mello"` as `"D'Mello"`).

/// Decode common named and numeric HTML entities in a single pass.
pub fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }

    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx + 1..];

        if let Some(semi_idx) = after_amp.find(';') {
            let entity = &after_amp[..semi_idx];
            if let Some(decoded) = decode_entity(entity) {
                out.push_str(&decoded);
                rest = &after_amp[semi_idx + 1..];
                continue;
            }
        }

        out.push('&');
        rest = after_amp;
    }

    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => Some("&".to_owned()),
        "lt" => Some("<".to_owned()),
        "gt" => Some(">".to_owned()),
        "quot" => Some("\"".to_owned()),
        "apos" => Some("'".to_owned()),
        "nbsp" => Some(" ".to_owned()),
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            let code = u32::from_str_radix(&entity[2..], 16).ok()?;
            char::from_u32(code).map(|c| c.to_string())
        }
        _ if entity.starts_with('#') => {
            let code = entity[1..].parse::<u32>().ok()?;
            char::from_u32(code).map(|c| c.to_string())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_numeric_apostrophe_in_artist_name() {
        assert_eq!(
            decode_html_entities("A.R. Rahman, Suzanne D&#039;Mello, Mohit Chauhan"),
            "A.R. Rahman, Suzanne D'Mello, Mohit Chauhan"
        );
    }

    #[test]
    fn decodes_hex_and_named_entities() {
        assert_eq!(
            decode_html_entities("Rock &amp; Roll &#x27;99 &quot;Live&quot;"),
            "Rock & Roll '99 \"Live\""
        );
    }

    #[test]
    fn leaves_plain_and_unknown_entities_unchanged() {
        assert_eq!(decode_html_entities("Mohit Chauhan"), "Mohit Chauhan");
        assert_eq!(decode_html_entities("A & B; C"), "A & B; C");
        assert_eq!(decode_html_entities("&unknown;"), "&unknown;");
    }
}
