use tinyasr::Word;

const DEFAULT_FILLERS: &[&str] = &["um", "umm", "uh", "uhh", "er", "err", "ah", "ahh", "hmm"];

/// Join recognized words into display text, respecting TinyASR's `join` flag
/// and preserving paragraph newlines emitted by `tinypar`.
pub fn join_words(words: &[Word]) -> String {
    let mut out = String::new();
    for w in words {
        if w.text.is_empty() {
            continue;
        }
        let needs_space = !out.is_empty()
            && !w.join
            && !out.ends_with('\n')
            && !w.text.starts_with('\n');
        if needs_space {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out
}

/// Remove standalone English hesitation fillers ("um", "uh", "hmm", etc.)
/// while keeping punctuation, capitalization at sentence boundaries, and
/// line breaks intact.
pub fn remove_fillers(text: &str, extra_fillers: &[String]) -> String {
    let mut paragraphs = Vec::new();
    for para in text.split('\n') {
        paragraphs.push(remove_fillers_line(para, extra_fillers));
    }
    paragraphs.join("\n").trim().to_string()
}

fn is_filler(word_lower: &str, extra_fillers: &[String]) -> bool {
    DEFAULT_FILLERS.contains(&word_lower)
        || extra_fillers
            .iter()
            .any(|f| f.eq_ignore_ascii_case(word_lower))
}

fn split_token(tok: &str) -> (&str, &str, &str) {
    let start = tok
        .find(|c: char| c.is_alphanumeric() || c == '\'')
        .unwrap_or(tok.len());
    let end = tok
        .rfind(|c: char| c.is_alphanumeric() || c == '\'')
        .map(|i| i + tok[i..].chars().next().map_or(0, char::len_utf8))
        .unwrap_or(start);
    if start >= end {
        (tok, "", "")
    } else {
        (&tok[..start], &tok[start..end], &tok[end..])
    }
}

fn capitalize_first(tok: &str) -> String {
    let mut out = String::with_capacity(tok.len());
    let mut done = false;
    for ch in tok.chars() {
        if !done && ch.is_alphabetic() {
            out.extend(ch.to_uppercase());
            done = true;
        } else {
            out.push(ch);
        }
    }
    out
}

fn remove_fillers_line(line: &str, extra_fillers: &[String]) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut capitalize_next = false;

    for raw in line.split_whitespace() {
        let (lead, core, trail) = split_token(raw);
        let core_lower = core.to_ascii_lowercase();

        if !core.is_empty() && is_filler(&core_lower, extra_fillers) {
            let had_sentence_end = trail.chars().any(|c| matches!(c, '.' | '?' | '!'));
            let was_capitalized = core.chars().next().is_some_and(char::is_uppercase);
            let prev_ended_sentence = kept.is_empty()
                || kept
                    .last()
                    .is_some_and(|p| p.ends_with(['.', '?', '!']));

            if had_sentence_end && !prev_ended_sentence {
                if let Some(last) = kept.last_mut() {
                    let trimmed = last.trim_end_matches([',', ';', ':']);
                    let base = trimmed.to_string();
                    *last = format!("{base}.");
                }
                capitalize_next = true;
            } else if was_capitalized && prev_ended_sentence {
                capitalize_next = true;
            }
            // Also drop a dangling comma on the previous word when a mid-sentence
            // filler was bracketed like "think, uh, we".
            if !had_sentence_end && trail.contains(',') {
                if let Some(last) = kept.last_mut() {
                    if last.ends_with(',') && !prev_ended_sentence {
                        // Only collapse "word, uh, next" if there's already a comma before
                        // (keep single comma if it separates clauses? Actually removing the
                        // trailing comma on `word,` reads cleaner for "think, uh, we").
                        last.pop();
                    }
                }
            }
            let _ = lead;
            continue;
        }

        if capitalize_next {
            kept.push(capitalize_first(raw));
            capitalize_next = false;
        } else {
            kept.push(raw.to_string());
        }
    }

    // Remove leading orphaned punctuation if a filler opened the line.
    if let Some(first) = kept.first_mut() {
        let cleaned = first.trim_start_matches([',', ';', ':']);
        if cleaned.len() != first.len() {
            *first = cleaned.to_string();
        }
    }
    kept.retain(|t| !t.is_empty());
    kept.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_with_join_flag_and_newlines() {
        let ws = vec![
            Word { text: "Hello,".into(), start: 0.0, end: 0.2, join: false },
            Word { text: "world.".into(), start: 0.2, end: 0.5, join: false },
            Word { text: "\nNew".into(), start: 1.0, end: 1.2, join: false },
            Word { text: "line.".into(), start: 1.2, end: 1.5, join: false },
        ];
        assert_eq!(join_words(&ws), "Hello, world.\nNew line.");
    }

    #[test]
    fn removes_fillers_and_fixes_caps() {
        assert_eq!(
            remove_fillers("Um, I think, uh, we should go.", &[]),
            "I think we should go."
        );
        assert_eq!(
            remove_fillers("Uh yeah. Hmm. Let's ship it.", &[]),
            "Yeah. Let's ship it."
        );
        assert_eq!(
            remove_fillers("We did that, um.", &[]),
            "We did that."
        );
        assert_eq!(
            remove_fillers("Like, maybe later.", &["like".to_string()]),
            "Maybe later."
        );
    }

    #[test]
    fn keeps_non_filler_words() {
        assert_eq!(
            remove_fillers("That sounds really useful.", &[]),
            "That sounds really useful."
        );
    }
}
