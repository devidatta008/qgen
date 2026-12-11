use std::fmt::Write as _;

use crate::export::format_payload_block;
use crate::storage::repo::StoredQuestion;

pub fn render_csv(accepted: &[StoredQuestion]) -> String {
    let mut out = String::from(
        "id,chapter_id,question_type,bloom_level,difficulty,tested_concepts,front_prompt,option_a,option_b,option_c,option_d,correct_label,detailed_explanation\n",
    );

    for entry in accepted {
        let q = &entry.item;
        let payload = format_payload_block(q);
        let front = if payload.is_empty() {
            q.stem.clone()
        } else {
            format!("{}\n\n{}", q.stem, payload)
        };

        let fields = [
            q.id.to_string(),
            q.chapter_id.clone(),
            format!("{:?}", q.question_type),
            format!("{:?}", q.bloom_level),
            format!("{:?}", q.difficulty),
            q.tested_concept_ids.join(";"),
            front,
            q.options[0].text.clone(),
            q.options[1].text.clone(),
            q.options[2].text.clone(),
            q.options[3].text.clone(),
            q.correct_label.to_string(),
            q.detailed_explanation.clone(),
        ];

        for (i, field) in fields.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(&mut out, "{}", csv_escape(field));
        }
        out.push('\n');
    }

    out
}

/// RFC-4180 CSV escaping plus CWE-1236 spreadsheet formula injection neutralization.
fn csv_escape(field: &str) -> String {
    let safe = sanitize_csv_formula(field);
    if safe.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

fn sanitize_csv_formula(field: &str) -> String {
    let mut chars = field.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let is_dangerous = match first {
        '=' | '@' | '\t' | '\r' => true,
        '+' | '-' => !is_safe_signed_measurement(chars.as_str()),
        _ => false,
    };
    if is_dangerous {
        format!("'{field}")
    } else {
        field.to_string()
    }
}

fn is_safe_signed_measurement(rest: &str) -> bool {
    let starts_numeric = rest
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit() || c == '.');
    starts_numeric && !rest.contains(['=', '+', '(', ')', '|', '!', '*', ';'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_neutralizes_spreadsheet_formulas_while_preserving_signed_units() {
        assert_eq!(csv_escape("=CMD|'/C calc'!A0"), "'=CMD|'/C calc'!A0");
        assert_eq!(csv_escape("=SUM(A1,A2)"), "\"'=SUM(A1,A2)\"");
        assert_eq!(csv_escape("@SUM(A1:A2)"), "'@SUM(A1:A2)");
        assert_eq!(csv_escape("\t=1+1"), "'\t=1+1");
        assert_eq!(csv_escape("-1+1"), "'-1+1");
        assert_eq!(csv_escape("-cmd()"), "'-cmd()");
        assert_eq!(csv_escape("-150 J"), "-150 J");
        assert_eq!(csv_escape("-32.96 kJ/mol"), "-32.96 kJ/mol");
    }
}
