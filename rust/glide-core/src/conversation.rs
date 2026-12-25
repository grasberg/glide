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
            // The same in Swedish.
            r"^vad (?:sa|sade|frågade|menade|nämnde|rekommenderade|föreslog|bestämde|kom) (?:jag|du|vi)\b",
            r"^vad (?:var|är) (?:min|mitt|din|ditt|vår|vårt) (?:senaste|förra|första) (?:fråga|svar|meddelande)\b",
            r"^(?:vad pratade vi om|(?:minns|kommer) du (?:ihåg )?vad (?:jag|vi) (?:sa|frågade|pratade om|kom fram till))\b",
            r"^(?:kan du )?(?:upprepa|förklara|sammanfatta|formulera om) (?:(?:ditt|det) (?:senaste |förra )?svar(?:et)?|vårt samtal|samtalet)\b",
            r"^(?:nej[, ]+)?du missförstod (?:mig|min fråga)\b",
        ])
        .unwrap(),
        visual: Regex::new(
            r"\b(?:screen|screenshot|display|visible|selected|highlighted|window|tab|page|link|button|dialog|menu|field|panel|cursor|icon|sidebar|error|heading|document|image|on the (?:left|right)|the other one|that other|skärm(?:en|bilden)?|syn(?:s|lig[at]?)|marker(?:ad|at|ade)|fönst(?:er|ret)|flik(?:en)?|sida(?:n)?|länk(?:en)?|knapp(?:en)?|dialogrutan?|meny(?:n)?|fält(?:et)?|ikon(?:en)?|fel(?:et|meddelandet)?|rubrik(?:en)?|dokument(?:et)?|bild(?:en)?|till (?:vänster|höger))\b",
        )
        .unwrap(),
        action: Regex::new(
            r"\b(?:click|press|select|open|close|launch|switch|scroll|type|copy|paste|move|drag|search|show|point|read|send|save|delete|run|play|do it|do that|try again|go to|bring up|navigate|take me|fill in|klicka|tryck|välj|öppna|stäng|starta|byt|skrolla|skriv|kopiera|klistra|flytta|dra|sök|visa|peka|läs|skicka|spara|ta bort|radera|kör|spela|gör (?:det|om)|försök igen|gå till|ta fram|fyll i)\b",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_about_the_conversation_needs_no_picture() {
        for words in [
            "What did you say?",
            "can you repeat your last answer",
            "Vad sa du?",
            "Vad frågade jag om",
            "vad var mitt första meddelande",
            "Kommer du ihåg vad vi pratade om i början?",
            "Kan du sammanfatta samtalet",
            "nej, du missförstod mig",
        ] {
            assert!(is_conversation_followup(words), "{words}");
        }
        for words in [
            "What did you click on the screen?",
            "Vad är det här?",
            "Vad sa du att knappen heter?",
            "Kan du sammanfatta sidan",
            "Kan du sammanfatta det",
            "Vad kom upp?",
            "Vad kom du fram till? Skriv det i dokumentet",
            "nej, jag menade den andra",
            "Öppna Word",
        ] {
            assert!(!is_conversation_followup(words), "{words}");
        }
    }
}
