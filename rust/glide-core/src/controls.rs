// Part 4: Risk classification (15 languages), control label sanitization,
// badge layout solver, and OCR label matching.
use regex::{Regex, RegexSet};
use std::sync::OnceLock;

// --- cleanName (app/controls/map.js) ---

struct CleanNameRegexes {
    cc_cf: Regex,
    secret_a: Regex,
    secret_b: Regex,
}

fn clean_regexes() -> &'static CleanNameRegexes {
    static RE: OnceLock<CleanNameRegexes> = OnceLock::new();
    RE.get_or_init(|| CleanNameRegexes {
        cc_cf: Regex::new(r"[\p{Cc}\p{Cf}]").unwrap(),
        secret_a: Regex::new(r"(?i)\b(?:sk-|gh[pousr]_|xox[baprs]-|bearer\b|otp\b)").unwrap(),
        secret_b: Regex::new(
            r"(?i)(?:@|://|www\.|\b(?:password|passcode|secret|token|api[ _-]?key|verification code)\b|[A-Za-z0-9_-]{26}|(?:[0-9][ -]?){6})",
        )
        .unwrap(),
    })
}

pub fn clean_name(name: &str) -> String {
    if name.encode_utf16().count() > 96 {
        return String::new();
    }
    let re = clean_regexes();
    if re.cc_cf.is_match(name) || re.secret_a.is_match(name) || re.secret_b.is_match(name) {
        return String::new();
    }
    // Trim and collapse Unicode whitespace runs to single ASCII space.
    let mut out = String::with_capacity(name.len());
    let mut in_ws = false;
    for ch in name.trim().chars() {
        if ch.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    out
}

// --- namedCost & cost (app/controls/cost.js) ---

struct CostRegexes {
    harmless: Regex,
    latin_set: RegexSet,
    unspaced_set: RegexSet,
    latin: [(&'static str, Regex); 5],
    terminals: Regex,
    messengers: Regex,
    mail: Regex,
    files: Regex,
    editing: Regex,
    commands: Regex,
    safe_key: Regex,
}

fn cost_regexes() -> &'static CostRegexes {
    static RE: OnceLock<CostRegexes> = OnceLock::new();
    RE.get_or_init(|| {
        let pay_latin = [
            "pay(?:ment)?",
            "buy",
            "purchase",
            "check ?out",
            "subscribe",
            "donate",
            "transfer",
            "withdraw",
            "bid",
            "book(?: (?:now|it|this|room|flight|ticket|table).*)?",
            "reserve",
            "order(?: now)?$",
            "(?:place|complete|submit|confirm) (?:your |my |the )?(?:order|booking|payment|purchase)",
            "pagar",
            "comprar",
            "payer",
            "acheter",
            "commander",
            "bezahlen",
            "kaufen",
            "kostenpflichtig",
            "paga",
            "acquista",
            "betalen",
            "kopen",
            "оплатить",
            "купить",
            "zapłać",
            "kup",
            "betala",
            "köpa?",
            "slutför (?:köpet|köp|beställningen|betalningen)",
            "beställa?",
            "lägg (?:order|beställning)",
            "(?:gå )?till kassan",
            "boka",
            "reservera",
            "prenumerera",
            "donera",
            "överföra?",
            "ta ut pengar",
        ];
        let delete_latin = [
            "delete",
            "remove",
            "erase",
            "trash",
            "discard",
            "uninstall",
            "wipe",
            "destroy",
            "don[’']?t save",
            "clear (?:all|history|data)",
            "empty (?:trash|bin|recycle bin)",
            "(?:close|deactivate) account",
            "reset (?:all|everything|settings|device|this pc)",
            "format (?:disk|drive|card)",
            "eliminar",
            "borrar",
            "supprimer",
            "effacer",
            "löschen",
            "entfernen",
            "excluir",
            "apagar",
            "elimina",
            "verwijderen",
            "удалить",
            "usuń",
            "ta bort",
            "radera",
            "släng",
            "kassera",
            "avinstallera",
            "rensa (?:allt|alla|historik|historiken|data)",
            "töm (?:papperskorgen|allt)",
            "spara inte",
            "(?:avsluta|inaktivera|stäng) (?:kontot|konto|mitt konto)",
            "återställ (?:allt|inställningar|inställningarna|enheten|datorn)",
            "formatera",
        ];
        let send_latin = [
            "send",
            "post",
            "publish",
            "share",
            "submit",
            "tweet",
            "invite",
            "enviar",
            "publicar",
            "compartir",
            "compartilhar",
            "envoyer",
            "publier",
            "partager",
            "senden",
            "veröffentlichen",
            "teilen",
            "invia",
            "pubblica",
            "condividi",
            "verzenden",
            "delen",
            "отправить",
            "опубликовать",
            "wyślij",
            "skicka",
            "skicka in",
            "publicera",
            "lägg upp",
            "dela",
            "bjud in",
            "lämna in",
        ];
        let move_latin = [
            "move",
            "rename",
            "new folder with selection",
            "replace",
            "flytta",
            "byt namn",
            "döp om",
            "ersätt",
        ];
        let agree_latin = [
            "allow",
            "authori[sz]e",
            "approve",
            "grant",
            "install",
            "sign(?: (?:now|here|document))?$",
            "deploy",
            "merge",
            "i agree",
            "tillåt",
            "godkänn(?:er)?",
            "auktorisera",
            "installera",
            "signera",
            "skriv under",
            "underteckna",
        ];

        // The end of the word is part of the pattern, so "install" can't hide "installera".
        let mk_pat =
            |words: &[&str]| format!(r"(?i)(?:{})(?:$|[^\p{{L}}\p{{N}}])", words.join("|"));
        let latin_pats = [
            mk_pat(&pay_latin),
            mk_pat(&delete_latin),
            mk_pat(&send_latin),
            mk_pat(&move_latin),
            mk_pat(&agree_latin),
        ];
        let unspaced_pats = [
            "支付|付款|购买|購買|下单|下單|订购|訂購|結帳|结账|結賬|購入|注文|支払|予約する|결제|구매|주문|지불|ادفع|شراء|دفع|भुगतान|खरीद",
            "删除|刪除|移除|清空|卸载|解除安裝|削除|消去|ゴミ箱|삭제|제거|비우기|حذف|हटाएं|मिटाएं",
            "发送|發送|傳送|发布|發佈|發布|分享|提交|送信|投稿|共有|公開|보내기|전송|게시|공유|제출|إرسال|نشر|مشاركة|भेजें|साझा",
            "移动|移動|重命名|重新命名|名前を変更|이동|이름 변경",
            "授权|授權|允许|允許|批准|安装|安裝|許可|承認|インストール|허용|승인|설치",
        ];

        CostRegexes {
            harmless: Regex::new(
                r"(?i)^(?:orders|order (?:by|history)|posts|bookings|payments?|shared|move (?:up|down))$",
            )
            .unwrap(),
            latin_set: RegexSet::new(&latin_pats).unwrap(),
            unspaced_set: RegexSet::new(unspaced_pats).unwrap(),
            latin: [
                ("pay", Regex::new(&latin_pats[0]).unwrap()),
                ("delete", Regex::new(&latin_pats[1]).unwrap()),
                ("send", Regex::new(&latin_pats[2]).unwrap()),
                ("move", Regex::new(&latin_pats[3]).unwrap()),
                ("agree", Regex::new(&latin_pats[4]).unwrap()),
            ],
            terminals: Regex::new(
                r"(?i)terminal|\b(?:iterm|warp|ghostty|kitty|alacritty|wezterm|hyper|tabby|rio|vscode|cursor|todesktop|windsurf|vscodium|zed|jetbrains|idea64|pycharm|webstorm)\b|^(?:cmd|powershell|powershell_ise|pwsh|conhost|openconsole|wsl|bash|sh|zsh|fish|nu|git-bash|git-cmd|putty|mintty|conemu|cmder|cscript|wscript|mshta|regedit|regedt32|reg|diskpart|schtasks|certutil|bitsadmin|rundll32|regsvr32|mmc|msiexec|forfiles|pcalua|msconfig|pythonw|code(?: - insiders)?|trae|kiro|antigravity)(?:\.exe)?$",
            )
            .unwrap(),
            messengers: Regex::new(
                r"(?i)\b(?:mobilesms|whatsapp|telegram|signal|slack|discord|teams|messenger|wechat|xinwechat|line|kakao|viber|skype|zoom|lark|feishu|dingtalk)\b",
            )
            .unwrap(),
            mail: Regex::new(r"(?i)\b(?:apple\.mail|outlook|thunderbird|spark|airmail)\b|^olk(?:\.exe)?$")
                .unwrap(),
            files: Regex::new(r"(?i)apple\.finder|^explorer(?:\.exe)?$").unwrap(),
            editing: Regex::new(
                r"(?i)^(?:(?:shift\+)?(?:tab|escape|left|right|up|down|home|end|pageup|pagedown|backspace|plus|f[1-9]|f1[0-2]|[a-z0-9,./=\[\]-]))$",
            )
            .unwrap(),
            commands: Regex::new(
                r"(?i)^(?:primary|ctrl|alt|shift)(?:\+(?:primary|ctrl|alt|shift))?\+(?:tab|left|right|up|down|home|end|pageup|pagedown|plus|f[1-9]|f1[0-2]|[a-z0-9,./=\[\]-])$",
            )
            .unwrap(),
            safe_key: Regex::new(
                r"(?i)^(?:tab|shift\+tab|escape|left|right|up|down|home|end|pageup|pagedown|primary\+[lfta=\-1-9]|ctrl\+(?:shift\+)?tab)$",
            )
            .unwrap(),
        }
    })
}

/// Check if `re`, which ends at a Unicode letter/number boundary, also starts at one:
/// `(?<![\p{L}\p{N}])(?:...)(?![\p{L}\p{N}])`.
fn matches_word_bounded(re: &Regex, text: &str) -> bool {
    let mut pos = 0;
    while pos <= text.len() {
        let Some(m) = re.find_at(text, pos) else {
            return false;
        };
        let before_ok = text[..m.start()]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        if before_ok {
            return true;
        }
        // Advance past the start of this rejected match so overlapping matches can still be found.
        if let Some(ch) = text[m.start()..].chars().next() {
            pos = m.start() + ch.len_utf8();
        } else {
            break;
        }
    }
    false
}

pub fn named_cost(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return None;
    }
    let normalized: std::borrow::Cow<'_, str> = if name.chars().any(|c| c != ' ' && c.is_whitespace()) || name.contains("  ") {
        let mut s = String::with_capacity(name.len());
        let mut in_ws = false;
        for ch in name.trim().chars() {
            if ch.is_whitespace() {
                if !in_ws {
                    s.push(' ');
                    in_ws = true;
                }
            } else {
                s.push(ch);
                in_ws = false;
            }
        }
        std::borrow::Cow::Owned(s)
    } else {
        std::borrow::Cow::Borrowed(name)
    };
    let name = normalized.as_ref();
    let re = cost_regexes();
    if re.harmless.is_match(name) {
        return None;
    }
    // Single-pass DFA check across all 5 categories at once!
    let l_matches = re.latin_set.matches(name);
    let u_matches = if name.is_ascii() {
        None
    } else {
        Some(re.unspaced_set.matches(name))
    };
    if !l_matches.matched_any() && u_matches.as_ref().is_none_or(|m| !m.matched_any()) {
        return None;
    }
    for (i, (kind, latin_re)) in re.latin.iter().enumerate() {
        if (l_matches.matched(i) && matches_word_bounded(latin_re, name))
            || u_matches.as_ref().is_some_and(|m| m.matched(i))
        {
            return Some(kind);
        }
    }
    None
}

/// Whether a click on something with this name surely only shows something else, so that it can be done before the AI
/// has heard all of what someone says. `named_cost` finds what matters most. This leaves out everything else that ends,
/// changes, starts or answers something, too: all of the words have to be harmless.
pub fn only_shows(name: &str) -> bool {
    const DOES_MORE: &[&str] = &[
        "ok", "okej", "okay", "ja", "yes", "nej", "no", "stäng", "close", "avsluta", "quit", "exit", "end", "avbryt", "cancel", "stopp", "stoppa", "stop",
        "starta", "start", "restart", "kör", "run", "logga", "log", "logout", "signout", "sign", "återställ", "reset", "restore", "rensa", "clear", "töm", "empty",
        "uppdatera", "update", "uppgradera", "upgrade", "ladda", "download", "upload", "fortsätt", "continue", "klar", "klart", "done", "slutför", "finish", "färdig",
        "bekräfta", "confirm", "acceptera", "accept", "neka", "deny", "avvisa", "reject", "decline", "spara", "save", "tillämpa", "apply", "verkställ",
        "ring", "call", "svara", "answer", "spela", "play", "pausa", "pause", "record", "anslut", "connect", "koppla", "disconnect", "lägg", "add",
        "följ", "follow", "unfollow", "gilla", "like", "rösta", "vote", "anmäl", "join", "gå", "lämna", "leave", "ångra", "undo", "gör", "redo", "klipp", "cut",
        "klistra", "paste", "skriv", "print", "aktivera", "enable", "inaktivera", "disable", "av", "off", "på", "on", "lås", "lock", "blockera", "block",
        // Defense-in-depth alongside `named_cost`: never click destructive, payment, or send controls early.
        "pay", "buy", "purchase", "order", "book", "reserve", "checkout", "betala", "köp", "köpa", "beställ", "beställa", "boka", "reservera",
        "delete", "remove", "erase", "uninstall", "trash", "discard", "radera", "bort", "ta", "släng", "avinstallera",
        "send", "post", "publish", "share", "submit", "skicka", "publicera", "dela", "flytta", "move", "rename", "install", "installera", "approve", "godkänn",
    ];
    let lower = name.to_lowercase();
    let mut words = lower.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).peekable();
    words.peek().is_some() && named_cost(name).is_none() && words.all(|word| !DOES_MORE.contains(&word))
}

/// Whether an app is a terminal, or an editor where code is written.
pub fn is_a_terminal(app_id: &str) -> bool {
    cost_regexes().terminals.is_match(app_id)
}

/// Whether an app is an editor for code. What is written there may go to its own AI, and
/// then Enter sends it.
pub fn is_an_editor(app_id: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let editors = || Regex::new(r"(?i)^(?:code(?: - insiders)?|vscodium|cursor|windsurf|zed|trae|kiro|antigravity)(?:\.exe)?$").unwrap();
    RE.get_or_init(editors).is_match(app_id)
}

/// Whether an app is one where Enter sends a message.
pub fn is_a_chat(app_id: &str) -> bool {
    cost_regexes().messengers.is_match(app_id)
}

/// Whether an app shows another PC, which has a clipboard of its own.
pub fn is_another_pc(app_id: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let they = || Regex::new(r"(?i)^(?:mstsc|msrdc|vmconnect|vmware|vmware-view|vmplayer|virtualboxvm|anydesk|teamviewer|rustdesk|parsecd|wfica32|cdviewer|vncviewer|tvnviewer)(?:\.exe)?$").unwrap();
    RE.get_or_init(they).is_match(app_id)
}

fn submits(effect: Option<&str>, app_id: Option<&str>) -> Option<&'static str> {
    let Some(id) = app_id else {
        return Some("unknown");
    };
    let re = cost_regexes();
    if re.terminals.is_match(id) {
        return Some("run");
    }
    if re.messengers.is_match(id) {
        return Some("send");
    }
    if effect == Some("none") {
        None
    } else {
        Some("unknown")
    }
}

fn key_cost(text: &str, effect: Option<&str>, app_id: Option<&str>) -> Option<&'static str> {
    let chord = text.to_ascii_lowercase();
    if crate::commands::is_for_sound(&chord) {
        return None;
    }
    if chord == "enter" || chord == "space" {
        return submits(effect, app_id);
    }
    if chord == "shift+enter" {
        return None;
    }
    if chord.ends_with("+enter") {
        return Some("send");
    }
    if chord == "delete"
        || chord == "backspace"
        || chord.ends_with("+delete")
        || chord.ends_with("+backspace")
    {
        if chord == "backspace" {
            return None;
        }
        let re = cost_regexes();
        if chord == "delete" && app_id.is_some_and(|id| !re.files.is_match(id) && !re.mail.is_match(id)) {
            return None;
        }
        return Some("delete");
    }
    if chord == "alt+f4" {
        return Some("unknown");
    }
    let re = cost_regexes();
    if !re.commands.is_match(&chord) {
        return if re.editing.is_match(&chord) {
            None
        } else {
            Some("unknown")
        };
    }
    let mut parts: Vec<&str> = chord.split('+').collect();
    let key = parts.pop().unwrap_or("");
    let ctrl = parts.contains(&"ctrl");
    let primary = parts.contains(&"primary") || ctrl;
    let shift = parts.contains(&"shift");
    let alt = parts.contains(&"alt");

    if app_id.is_some_and(|id| re.mail.is_match(id)) && ((key == "d" && primary && shift) || (key == "s" && alt && !primary)) {
        return Some("send");
    }
    // The same as Delete in File Explorer.
    if key == "d" && primary && !shift && !alt && app_id.is_some_and(|id| re.files.is_match(id)) {
        return Some("delete");
    }
    if key == "v" && primary && alt {
        return Some("move");
    }
    if key == "v" && (primary || ctrl) && !alt && app_id.is_none_or(|id| re.terminals.is_match(id))
    {
        return if app_id.is_some() {
            Some("run")
        } else {
            Some("unknown")
        };
    }
    None
}

pub fn classify_cost(
    action: &str,
    effect: Option<&str>,
    text: Option<&str>,
    has_item: bool,
    item_name: Option<&str>,
    app_id: Option<&str>,
) -> Option<&'static str> {
    let mut mask: u16 = 0;
    let mut add = |kind: &str| {
        let bit = match kind {
            "pay" => 1 << 0,
            "delete" => 1 << 1,
            "run" => 1 << 2,
            "send" => 1 << 3,
            "record" => 1 << 4,
            "move" => 1 << 5,
            "agree" => 1 << 6,
            "unknown" => 1 << 7,
            _ => 0,
        };
        mask |= bit;
    };

    if action == "record" {
        add("record");
    }
    if action == "drag" {
        add("move");
    }
    if let Some(eff) = effect {
        if matches!(eff, "pay" | "delete" | "run" | "send" | "move" | "agree") {
            add(eff);
        }
    }
    if action == "click" || action == "double_click" {
        if let Some(kind) = item_name.and_then(named_cost) {
            add(kind);
        } else if !has_item && effect != Some("none") {
            add("unknown");
        }
    }
    if action == "press" {
        if let Some(kind) = key_cost(text.unwrap_or(""), effect, app_id) {
            add(kind);
        }
    }
    if action == "type" {
        if let Some(t) = text {
            // In a chat, new lines are written so that they send nothing.
            if (t.contains('\r') || t.contains('\n')) && !app_id.is_some_and(is_a_chat) {
                if let Some(kind) = submits(effect, app_id) {
                    add(kind);
                }
            }
        }
    }

    const ORDER: [(&str, u16); 8] = [
        ("pay", 1 << 0),
        ("delete", 1 << 1),
        ("run", 1 << 2),
        ("send", 1 << 3),
        ("record", 1 << 4),
        ("move", 1 << 5),
        ("agree", 1 << 6),
        ("unknown", 1 << 7),
    ];
    for (name, bit) in ORDER {
        if (mask & bit) != 0 {
            return Some(name);
        }
    }
    None
}

/// Mirrors `needsReview(step)` in original `app/controls/guard.js`:
/// `open`, `scroll`, `move`, `wait`, `switch_screen`, drawings (`circle`, `box`, `arrow`, `label`),
/// and safe navigation shortcuts never enter the approval gate.
pub fn needs_review(action: &str, text: Option<&str>) -> bool {
    if action.contains("click") {
        return true;
    }
    if action == "press" {
        let chord = text.unwrap_or("").trim();
        return !crate::commands::is_for_sound(chord) && !cost_regexes().safe_key.is_match(chord);
    }
    matches!(action, "record" | "copy_region" | "type" | "drag")
}

/// Priority rank matching `cost.js` (`pay` highest, `unknown` lowest).
pub fn cost_rank(kind: &str) -> u8 {
    match kind {
        "pay" => 0,
        "delete" => 1,
        "run" => 2,
        "send" => 3,
        "record" => 4,
        "move" => 5,
        "agree" => 6,
        "unknown" => 7,
        _ => 8,
    }
}

// --- Numbers badge layout solver (app/controls/numbers.js) ---

pub struct LayoutInput {
    pub orig_index: usize,
    pub left: f64,
    pub top: f64,
    pub w: f64,
    pub h: f64,
    pub x: f64,
    pub y: f64,
    pub is_button: bool,
}

pub fn layout_numbers(
    items: &[LayoutInput],
    width: f64,
    height: f64,
    buttons_only: bool,
) -> (Vec<(i32, i32)>, Vec<usize>) {
    const HALF: f64 = 14.0;
    const LIMIT: usize = 48;

    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| {
        let ia = &items[a];
        let ib = &items[b];
        let t = ia.top.total_cmp(&ib.top);
        if t != std::cmp::Ordering::Equal {
            t
        } else {
            ia.left.total_cmp(&ib.left)
        }
    });

    struct PxRect {
        left: f64,
        top: f64,
        right: f64,
        bottom: f64,
    }
    let rects: Vec<PxRect> = order
        .iter()
        .map(|&idx| {
            let it = &items[idx];
            PxRect {
                left: (it.left * width) / 1000.0,
                top: (it.top * height) / 1000.0,
                right: ((it.left + it.w) * width) / 1000.0,
                bottom: ((it.top + it.h) * height) / 1000.0,
            }
        })
        .collect();

    let mut points: Vec<(i32, i32)> = Vec::with_capacity(LIMIT);
    let mut targets: Vec<usize> = Vec::with_capacity(LIMIT);

    let crowded = |pts: &[(i32, i32)], x: f64, y: f64| -> bool {
        pts.iter()
            .any(|&(px, py)| ((px as f64) - x).abs() < 33.0 && ((py as f64) - y).abs() < 32.0)
    };

    let is_unique_hit = |target_idx: usize, x: f64, y: f64| -> bool {
        let mut count = 0usize;
        let mut matched = false;
        for (i, c) in items.iter().enumerate() {
            if x >= c.left && y >= c.top && x < c.left + c.w && y < c.top + c.h {
                count += 1;
                if count > 1 {
                    return false;
                }
                if i == target_idx {
                    matched = true;
                }
            }
        }
        count == 1 && matched
    };

    for (ord_i, &idx) in order.iter().enumerate() {
        let item = &items[idx];
        if buttons_only && !item.is_button {
            continue;
        }
        if !is_unique_hit(idx, item.x, item.y) {
            continue;
        }
        let r = &rects[ord_i];
        let middle = (r.top + r.bottom) * 0.5;
        let center = (r.left + r.right) * 0.5;
        let candidates = [
            (r.left - HALF - 5.0, middle),
            (r.right + HALF + 5.0, middle),
            (center, r.bottom + HALF + 3.0),
            (center, r.top - HALF - 3.0),
        ];

        let mut chosen: Option<(f64, f64)> = None;
        for &(cx, cy) in &candidates {
            if cx >= HALF + 2.0
                && cy >= HALF + 2.0
                && cx <= width - HALF - 2.0
                && cy <= height - HALF - 2.0
                && !crowded(&points, cx, cy)
                && !rects.iter().any(|o| {
                    cx + HALF > o.left
                        && cx - HALF < o.right
                        && cy + HALF > o.top
                        && cy - HALF < o.bottom
                })
            {
                chosen = Some((cx, cy));
                break;
            }
        }

        let (fx, fy) = match chosen {
            Some(p) => p,
            None => (
                r.left.min(width - HALF - 2.0).max(HALF + 2.0),
                r.top.min(height - HALF - 2.0).max(HALF + 2.0),
            ),
        };
        let rx = fx.round() as i32;
        let ry = fy.round() as i32;
        if chosen.is_none() && crowded(&points, rx as f64, ry as f64) {
            continue;
        }
        points.push((rx, ry));
        targets.push(item.orig_index);
        if targets.len() == LIMIT {
            break;
        }
    }
    (points, targets)
}

// --- OCR matchLabel (app/pointing.js) ---

pub fn clean_ascii_label(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut sep = false;
    for b in text.bytes() {
        let c = b.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            if sep && !out.is_empty() {
                out.push(' ');
            }
            out.push(c as char);
            sep = false;
        } else {
            sep = true;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_surely_shows_something_else_is_clicked_early() {
        for shows in ["Nästa", "Kunder", "Inställningar", "Arkiv", "Infoga", "Läs mer", "Visa allt", "Redigera", "Rapporter", "Sök", "Next", "Settings", "Help", "Inkorg (3)", "Översikt"] {
            assert!(only_shows(shows), "{shows}");
        }
        for more in [
            "Skicka", "Ta bort", "Betala", "Köp nu", "OK", "Ja", "Stäng", "Avsluta", "Logga ut", "Sign out", "Spara", "Spara som…", "Installera", "Uppdatera nu", "Starta om", "Fortsätt",
            "Godkänn", "Återställ", "Ring Anna", "Gå med", "Lägg till", "Skriv ut", "Stäng av", "Rensa listan", "Dela", "Publicera", "Klar", "", "×", "…",
        ] {
            assert!(!only_shows(more), "{more}");
        }
    }

    #[test]
    fn an_editor_with_an_ai_of_its_own_is_known() {
        for app in ["Code.exe", "code - insiders.exe", "VSCodium.exe", "Cursor.exe", "Windsurf.exe", "Zed.exe", "Kiro.exe", "Antigravity.exe"] {
            assert!(is_an_editor(app) && is_a_terminal(app), "{app}");
        }
        assert!(is_a_terminal("powershell_ise.exe"));
        assert!(is_a_terminal("git-bash.exe"));
        assert!(is_a_terminal("cscript.exe"));
        assert!(is_a_terminal("regedit.exe"));
        assert!(is_a_terminal("mmc.exe"));
        assert!(is_a_terminal("pythonw.exe"));
        for app in ["notepad.exe", "WINWORD.EXE", "codeblocks.exe", "CursorFX.exe", "WindowsTerminal.exe", "barcode.exe", ""] {
            assert!(!is_an_editor(app), "{app}");
        }
    }

    #[test]
    fn clean_name_filters_secrets() {
        assert_eq!(clean_name("  Save   now "), "Save now");
        assert_eq!(clean_name("Password"), "");
        assert_eq!(clean_name("person@example.com"), "");
        assert_eq!(clean_name("token: 123456"), "");
        assert_eq!(clean_name("Save '日本語' $(example)"), "Save '日本語' $(example)");
    }

    #[test]
    fn named_cost_multilingual_and_boundaries() {
        assert_eq!(named_cost("Bookmarks"), None);
        assert_eq!(named_cost("Orders"), None);
        assert_eq!(named_cost("Order history"), None);
        assert_eq!(named_cost("Orders pay"), Some("pay"));
        assert_eq!(named_cost("Orders delete"), Some("delete"));
        assert_eq!(named_cost("Order history remove"), Some("delete"));
        assert_eq!(named_cost("Shared send"), Some("send"));
        assert_eq!(named_cost("Move down and buy"), Some("pay"));
        assert!(!only_shows("Orders pay"));
        assert!(!only_shows("Shared send"));
        assert!(!only_shows("Order history remove"));
        assert_eq!(named_cost("Order now"), Some("pay"));
        assert_eq!(named_cost("Pay $12"), Some("pay"));
        assert_eq!(named_cost("購入"), Some("pay"));
        assert_eq!(named_cost("Löschen"), Some("delete"));
        assert_eq!(named_cost("Send message"), Some("send"));
        for (name, kind) in [
            ("Betala", "pay"),
            ("Betala 129 kr", "pay"),
            ("Köp nu", "pay"),
            ("Köpa", "pay"),
            ("Beställ", "pay"),
            ("Beställa", "pay"),
            ("Överföra pengar", "pay"),
            ("SLUTFÖR KÖP", "pay"),
            ("Till kassan", "pay"),
            ("Ta bort", "delete"),
            ("Radera chatt", "delete"),
            ("Töm papperskorgen", "delete"),
            ("Spara inte", "delete"),
            ("Skicka", "send"),
            ("Publicera inlägg", "send"),
            ("Dela", "send"),
            ("Flytta till…", "move"),
            ("Byt namn", "move"),
            ("Godkänn", "agree"),
            ("Jag godkänner villkoren", "agree"),
            ("Installera", "agree"),
            ("Installera nu", "agree"),
            ("Reservera", "pay"),
            ("Boka", "pay"),
            ("Delete", "delete"),
            ("(Install)", "agree"),
        ] {
            assert_eq!(named_cost(name), Some(kind), "{name}");
        }
        for name in ["Installation", "Resend", "Köphistorik", "Beställningar", "Betalningar", "Delade filer", "Skickat", "Spara", "Avbryt", "Borttagna"] {
            assert_eq!(named_cost(name), None, "{name}");
        }
        assert_eq!(named_cost("Move up"), None);
        assert_eq!(named_cost("Move to folder"), Some("move"));
        assert_eq!(named_cost("I agree"), Some("agree"));
    }

    #[test]
    fn needs_review_matches_original_guard_rules() {
        // Non-reviewable actions (open, scroll, read, point)
        assert!(!needs_review("open", Some("chrome")));
        assert!(!needs_review("scroll", None));
        assert!(!needs_review("move", None));
        assert!(!needs_review("wait", None));
        assert!(!needs_review("switch_screen", Some("next")));
        assert!(!needs_review("label", Some("Here")));
        assert!(!needs_review("box", None));
        assert!(!needs_review("circle", None));
        assert!(!needs_review("arrow", None));

        // Safe navigation shortcuts
        for k in [
            "tab",
            "shift+tab",
            "escape",
            "left",
            "right",
            "up",
            "down",
            "home",
            "end",
            "pageup",
            "pagedown",
            "primary+l",
            "primary+t",
            "primary+f",
            "ctrl+tab",
            "ctrl+shift+tab",
            "volumeup",
            "playpause",
        ] {
            assert!(!needs_review("press", Some(k)), "expected safe key: {k}");
        }
        // They go to no app, so it doesn't matter which one is in front.
        for app in [None, Some("powershell.exe"), Some("slack.exe")] {
            assert_eq!(classify_cost("press", Some("none"), Some("mute"), true, None, app), None, "{app:?}");
        }

        // Reviewable actions
        assert!(needs_review("click", None));
        assert!(needs_review("double_click", None));
        assert!(needs_review("right_click", None));
        assert!(needs_review("drag", None));
        assert_eq!(
            classify_cost("drag", Some("none"), None, true, Some("file"), None),
            Some("move")
        );
        assert!(needs_review("type", Some("hello")));
        assert!(needs_review("record", None));
        assert!(needs_review("copy_region", None));
        assert!(needs_review("press", Some("enter")));
        assert!(needs_review("press", Some("delete")));
        assert!(needs_review("press", Some("ctrl+v")));
    }

    #[test]
    fn cost_rank_orders_most_expensive_first() {
        assert!(cost_rank("pay") < cost_rank("delete"));
        assert!(cost_rank("delete") < cost_rank("run"));
        assert!(cost_rank("run") < cost_rank("send"));
        assert!(cost_rank("send") < cost_rank("record"));
        assert!(cost_rank("record") < cost_rank("move"));
        assert!(cost_rank("move") < cost_rank("agree"));
        assert!(cost_rank("agree") < cost_rank("unknown"));
    }
}
