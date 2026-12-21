// Part 13: Workflow learning command parser & workflow management prefix matching
// (app/workflow-learning.js & app/workflows.js).
use crate::lang::t;
use crate::commands::without_command_prefix;
use regex::Regex;
use std::sync::OnceLock;

struct WorkflowRegexes {
    learn_prefix: Regex,
    cancel: Regex,
    review: Regex,
    learn: Regex,
    manage: Regex,
    run_wf: Regex,
    save: Regex,
    gap: Regex,
}

fn wf_regexes() -> &'static WorkflowRegexes {
    static RE: OnceLock<WorkflowRegexes> = OnceLock::new();
    RE.get_or_init(|| WorkflowRegexes {
        learn_prefix: Regex::new(r"(?i)^(?:learn|review|cancel)\s+workflows?\b").unwrap(),
        cancel: Regex::new(r"(?i)^cancel\s+workflow$").unwrap(),
        review: Regex::new(r"(?i)^review\s+workflow$").unwrap(),
        learn: Regex::new(r"(?i)^learn\s+workflow\s+([a-z][a-z0-9 -]*)$").unwrap(),
        manage: Regex::new(r"(?i)^(?:(?:save|delete)\s+workflow|list\s+workflows)\b").unwrap(),
        run_wf: Regex::new(r"(?i)^run\s+workflow\b").unwrap(),
        save: Regex::new(r"(?i)^save\s+workflow\s+([^\[]*?)\s*(\[.*\])$").unwrap(),
        gap: Regex::new(r"\{\{\s*([\p{L}\p{N}_-]+)\s*\}\}").unwrap(),
    })
}

/// What someone wants done with their saved workflows.
#[derive(Debug, PartialEq, Eq)]
pub enum WorkflowCmd {
    List,
    /// A name and its commands, exactly as typed.
    Save(String, Vec<String>),
    Delete(String),
    /// A name and what goes in its gap.
    Run(String, Option<String>),
    /// Something that looks like a workflow command but isn't one, and why.
    Unclear(&'static str),
}

fn how_to() -> &'static str {
    t(
        "Try `save workflow find-text [\"find on page\",\"type {{query}}\"]`, `run workflow find-text with tickets`, `list workflows` or `delete workflow find-text`.",
        "Prova `save workflow hitta-text [\"find on page\",\"skriv {{sökord}}\"]`, `run workflow hitta-text with biljetter`, `list workflows` eller `delete workflow hitta-text`.",
    )
}

/// `Find Text.` and `find-text` are the same workflow.
fn workflow_name(raw: &str) -> Option<String> {
    let name = raw
        .trim()
        .trim_end_matches(['.', '!', '?', ','])
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-");
    let ok = name.chars().next().is_some_and(char::is_alphabetic)
        && name.chars().count() <= 48
        && name.chars().all(|c| c.is_alphanumeric() || c == '-');
    ok.then_some(name)
}

pub fn workflow_command(text: &str) -> WorkflowCmd {
    let bad_name = t(
        "Use letters, numbers and hyphens for a workflow name, up to 48.",
        "Använd bokstäver, siffror och bindestreck i namnet, högst 48 tecken.",
    );
    let line = without_command_prefix(text.trim());
    let line = line.trim();
    if let Some(cap) = wf_regexes().save.captures(line) {
        let Some(name) = workflow_name(&cap[1]) else {
            return WorkflowCmd::Unclear(bad_name);
        };
        return match serde_json::from_str::<Vec<String>>(&cap[2]) {
            Ok(commands) if (1..=8).contains(&commands.len()) => WorkflowCmd::Save(name, commands),
            Ok(_) => WorkflowCmd::Unclear(t("A workflow has 1 to 8 commands.", "Ett arbetsflöde har 1 till 8 kommandon.")),
            Err(_) => WorkflowCmd::Unclear(how_to()),
        };
    }
    let mut words = line.splitn(3, char::is_whitespace);
    let verb = words.next().unwrap_or_default().to_lowercase();
    words.next();
    let rest = words.next().unwrap_or_default().trim();
    match verb.as_str() {
        "list" => WorkflowCmd::List,
        "delete" if !rest.is_empty() => match workflow_name(rest) {
            Some(name) => WorkflowCmd::Delete(name),
            None => WorkflowCmd::Unclear(bad_name),
        },
        "run" if !rest.is_empty() => {
            // Letters like İ change length in lower case, so look in the text itself.
            let with = rest
                .char_indices()
                .map(|(i, _)| i)
                .find(|&i| rest.get(i..i + 6).is_some_and(|w| w.eq_ignore_ascii_case(" with ")));
            let (name, value) = match with {
                Some(i) => (&rest[..i], Some(rest[i + 6..].trim().to_string())),
                None => (rest, None),
            };
            match workflow_name(name) {
                Some(name) => WorkflowCmd::Run(name, value.filter(|v| !v.is_empty())),
                None => WorkflowCmd::Unclear(bad_name),
            }
        }
        _ => WorkflowCmd::Unclear(how_to()),
    }
}

/// Saving and deleting only work by typing (FLOW-5). Speech can mishear a name.
pub fn only_by_typing(text: &str) -> bool {
    let line = without_command_prefix(text.trim()).to_lowercase();
    wf_regexes().manage.is_match(&line) && !line.starts_with("list")
}

/// The names of the gaps in a command, such as `query` in `type {{query}}`.
pub fn gaps(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for cap in wf_regexes().gap.captures_iter(text) {
        let name = cap[1].to_lowercase();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Put `value` in every gap. It stays plain text, whatever it says (FLOW-2).
pub fn fill_gaps(text: &str, value: &str) -> String {
    wf_regexes()
        .gap
        .replace_all(text, regex::NoExpand(value))
        .into_owned()
}

pub enum LearningCmd {
    Cancel,
    Review,
    Invalid,
    Learn(String),
}

pub fn learning_command(text: &str) -> Option<LearningCmd> {
    let line = without_command_prefix(text.trim());
    let re = wf_regexes();
    if !re.learn_prefix.is_match(&line) {
        return None;
    }
    if re.cancel.is_match(&line) {
        return Some(LearningCmd::Cancel);
    }
    if re.review.is_match(&line) {
        return Some(LearningCmd::Review);
    }
    if let Some(cap) = re.learn.captures(&line) {
        let raw = cap[1].to_ascii_lowercase();
        let mut name = String::with_capacity(raw.len());
        let mut prev_space = false;
        for ch in raw.chars() {
            if ch == ' ' {
                if !prev_space {
                    name.push('-');
                    prev_space = true;
                }
            } else {
                name.push(ch);
                prev_space = false;
            }
        }
        if !name.is_empty() && name.len() <= 48 {
            return Some(LearningCmd::Learn(name));
        }
    }
    Some(LearningCmd::Invalid)
}

pub fn manages_workflows(text: &str) -> bool {
    if learning_command(text).is_some() {
        return true;
    }
    let req = without_command_prefix(text.trim());
    wf_regexes().manage.is_match(&req)
}

pub fn is_workflow(text: &str) -> bool {
    if manages_workflows(text) {
        return true;
    }
    let req = without_command_prefix(text.trim());
    wf_regexes().run_wf.is_match(&req)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_commands_keep_what_was_typed() {
        use WorkflowCmd::*;
        let steps = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            workflow_command(r#"save workflow find-text ["find on page","type {{query}}"]"#),
            Save("find-text".into(), steps(&["find on page", "type {{query}}"]))
        );
        assert_eq!(
            workflow_command(r#"Save workflow Öppna rapport ["type Hej [Sam]"]"#),
            Save("öppna-rapport".into(), steps(&["type Hej [Sam]"]))
        );
        assert_eq!(
            workflow_command("run workflow Find Text with Ferry tickets, with Sam."),
            Run("find-text".into(), Some("Ferry tickets, with Sam.".into()))
        );
        assert_eq!(workflow_command("Run workflow find-text."), Run("find-text".into(), None));
        assert_eq!(workflow_command("run workflow x with ."), Run("x".into(), Some(".".into())));
        assert_eq!(workflow_command("delete workflow find-text"), Delete("find-text".into()));
        assert_eq!(workflow_command("list workflows"), List);
        for bad in [
            "save workflow",
            "save workflow x",
            "save workflow x []",
            "save workflow x [1]",
            r#"save workflow ../x ["wait"]"#,
            r#"save workflow x ["a","a","a","a","a","a","a","a","a"]"#,
            "run workflow",
            "delete workflow ",
            "learn workflow x",
        ] {
            assert!(matches!(workflow_command(bad), Unclear(_)), "{bad}");
        }
    }

    #[test]
    fn a_gap_is_filled_with_plain_text() {
        assert_eq!(gaps("type {{ query }} and {{QUERY}}"), ["query"]);
        assert_eq!(gaps("type {{a}} {{b}}").len(), 2);
        assert!(gaps("type {}").is_empty());
        assert_eq!(fill_gaps("{{query}}!", "$0 {{query}} press enter"), "$0 {{query}} press enter!");
    }

    #[test]
    fn saving_and_deleting_need_typing() {
        assert!(only_by_typing("Save workflow x"));
        assert!(only_by_typing("delete workflow x."));
        assert!(!only_by_typing("list workflows"));
        assert!(!only_by_typing("run workflow x"));
    }
}
