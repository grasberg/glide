// Part 19: Conversation follow-up cue classifier (app/conversation.js).
use regex::{Regex, RegexSet};
use std::sync::OnceLock;

struct ConvRegexes {
    follow_ups: RegexSet,
    visual: Regex,
    action: Regex,
}

fn conv_regexes() -> &'static ConvRegexes {
    static RE: OnceLock<ConvRegexes> = OnceLock::new();
    RE.get_or_init(|| ConvRegexes {
        follow_ups: RegexSet::new([
            r"^(?:what|which (?:one|option|name)) did (?:i|you|we) (?:just |originally )?(?:say|ask|mean|mention|choose|pick|recommend|call|decide|discuss)\b",
            r"^what (?:was|were) (?:my|your|our) (?:last|previous|original|first) (?:answer|question|message|choice)\b",
            r"^(?:what were we (?:talking about|discussing)|do you remember what (?:i|we) (?:said|asked|discussed))\b",
            r"^(?:can you )?(?:repeat|rephrase|explain|summarize) (?:that answer|your (?:last |previous )?(?:answer|reply)|our conversation)\b",
            r"^(?:(?:no|actually|sorry)[, ]+)?(?:i (?:meant|was (?:asking|talking) about|had that backwards)|that(?:'s| is) not what i (?:meant|asked)|you misunderstood (?:me|my question))\b",
            r"^why (?:did you |do you (?:keep )?)(?:misunderstand|misread) (?:me|my question)\b",
        ])
        .unwrap(),
        visual: Regex::new(
            r"\b(?:screen|screenshot|display|visible|selected|highlighted|window|tab|page|link|button|dialog|menu|field|panel|cursor|icon|sidebar|error|heading|document|image|on the (?:left|right))\b",
        )
        .unwrap(),
        action: Regex::new(
            r"\b(?:click|press|select|open|close|launch|switch|scroll|type|copy|paste|move|drag|search|show|point|read|send|save|delete|run|play|do it|do that|try again|go to|bring up|navigate|take me|fill in)\b",
        )
        .unwrap(),
    })
}

pub fn is_conversation_followup(text: &str) -> bool {
    let lower = text.trim().to_lowercase().replace('\u{2019}', "'");
    let mut question = String::with_capacity(lower.len());
    let mut in_ws = false;
    for ch in lower.chars() {
        if ch.is_whitespace() {
            if !in_ws {
                question.push(' ');
                in_ws = true;
            }
        } else {
            question.push(ch);
            in_ws = false;
        }
    }
    let re = conv_regexes();
    !re.visual.is_match(&question)
        && !re.action.is_match(&question)
        && re.follow_ups.is_match(&question)
}

