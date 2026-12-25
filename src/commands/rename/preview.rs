use super::{
    AdvancedRenamePayload, RenamePreviewEntry, RenamePreviewResult, RenamePreviewRow, SequenceMode,
    SequencePlacement,
};
use regex::{Regex, RegexBuilder};

fn split_ext(name: &str) -> (&str, &str) {
    let Some(dot) = name.rfind('.') else {
        return (name, "");
    };
    if dot == 0 || dot + 1 == name.len() {
        return (name, "");
    }
    name.split_at(dot)
}

fn to_alpha(n: i64) -> String {
    if n < 0 {
        return String::new();
    }
    let mut num = n;
    let mut out = String::new();
    loop {
        let rem = (num % 26) as u8;
        out.insert(0, (b'A' + rem) as char);
        num = (num / 26) - 1;
        if num < 0 {
            break;
        }
    }
    out
}

fn left_pad_zeros(value: &str, width: usize) -> String {
    if width == 0 || value.len() >= width {
        return value.to_string();
    }
    format!("{}{}", "0".repeat(width - value.len()), value)
}

fn format_sequence(index: usize, payload: &AdvancedRenamePayload) -> String {
    let value = payload
        .sequence_start
        .saturating_add((index as i64).saturating_mul(payload.sequence_step));
    match payload.sequence_mode {
        SequenceMode::None => String::new(),
        SequenceMode::Numeric => {
            let pad = payload.sequence_pad.clamp(0, 64) as usize;
            left_pad_zeros(&value.to_string(), pad)
        }
        SequenceMode::Alpha => {
            let alpha_index = value.saturating_sub(1).max(0);
            to_alpha(alpha_index)
        }
    }
}

fn has_group(pattern: &Regex, name: &str) -> bool {
    name.parse::<usize>()
        .is_ok_and(|index| index < pattern.captures_len())
        || pattern.capture_names().flatten().any(|group| group == name)
}

/// Prepares a replacement for `Regex::replace_all` and tells whether it holds the
/// sequence number. The regex syntax reads `$1_copy` as a group named `1_copy`
/// and `$n` as a group named `n`, and drops groups that do not exist. Here a
/// name ends where a real group does, and `$n` is the number unless the pattern
/// has a group `n` itself.
fn replacement_template(
    replacement: &str,
    pattern: &Regex,
    sequence: Option<&str>,
) -> (String, bool) {
    let mut template = String::with_capacity(replacement.len());
    let mut numbered = false;
    let mut rest = replacement;
    while let Some(at) = rest.find('$') {
        template.push_str(&rest[..at]);
        let reference = &rest[at + 1..];
        let length = reference
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        let group = (1..=length)
            .rev()
            .map(|end| &reference[..end])
            .find(|name| has_group(pattern, name));
        rest = match (group, sequence) {
            (Some(name), _) => {
                template.push_str(&format!("${{{name}}}"));
                &reference[name.len()..]
            }
            (None, Some(number)) if reference.starts_with('n') => {
                template.push_str(number);
                numbered = true;
                &reference[1..]
            }
            // `$$` and `${name}` keep the meaning they have for the regex.
            _ => {
                let end = usize::from(reference.starts_with('$')).max(length);
                template.push('$');
                template.push_str(&reference[..end]);
                &reference[end..]
            }
        };
    }
    template.push_str(rest);
    (template, numbered)
}

pub(crate) fn compute_advanced_rename_preview(
    entries: &[RenamePreviewEntry],
    payload: &AdvancedRenamePayload,
) -> RenamePreviewResult {
    let mut error: Option<String> = None;
    // Spaces are part of what to look for, also at the ends or on their own.
    let pattern = if payload.regex.is_empty() {
        None
    } else {
        match RegexBuilder::new(&payload.regex)
            .case_insensitive(!payload.case_sensitive)
            .build()
        {
            Ok(regex) => Some(regex),
            Err(err) => {
                error = Some(format!("Invalid regex: {err}"));
                None
            }
        }
    };
    let uses_sequence = payload.sequence_mode != SequenceMode::None;

    let rows = entries
        .iter()
        .enumerate()
        .map(|(idx, entry)| {
            let source = entry.name.as_str();
            let (source_stem, source_ext) = if payload.keep_extension {
                split_ext(source)
            } else {
                (source, "")
            };
            let working_source = if payload.keep_extension {
                source_stem
            } else {
                source
            };
            let seq = format_sequence(idx, payload);
            // The number goes where `$n` asks for it, or else to the chosen end.
            let mut numbered = false;
            let mut fill = |text: &str| {
                if !uses_sequence || !text.contains("$n") {
                    return text.to_string();
                }
                numbered = true;
                text.replace("$n", &seq)
            };
            let prefix = fill(&payload.prefix);
            let suffix = fill(&payload.suffix);

            let mut next = if let Some(regex) = pattern.as_ref() {
                let sequence = uses_sequence.then_some(seq.as_str());
                let (template, has_number) =
                    replacement_template(&payload.replacement, regex, sequence);
                numbered |= has_number;
                regex
                    .replace_all(working_source, template.as_str())
                    .to_string()
            } else if payload.regex.is_empty() && !payload.replacement.is_empty() {
                fill(&payload.replacement)
            } else {
                working_source.to_string()
            };

            if payload.keep_extension {
                next.push_str(source_ext);
            }

            if !prefix.is_empty() || !suffix.is_empty() {
                let (stem, ext) = split_ext(&next);
                next = format!("{prefix}{stem}{suffix}{ext}");
            }

            if uses_sequence && !numbered {
                let (stem, ext) = split_ext(&next);
                next = match payload.sequence_placement {
                    SequencePlacement::Start => format!("{seq}{stem}{ext}"),
                    SequencePlacement::End => format!("{stem}{seq}{ext}"),
                };
            }

            RenamePreviewRow {
                original: source.to_string(),
                next,
            }
        })
        .collect();

    RenamePreviewResult { rows, error }
}
