// Part 13: Workflow learning command parser & workflow management prefix matching
// (app/workflow-learning.js & app/workflows.js).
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
    })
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

