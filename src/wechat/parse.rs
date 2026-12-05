//! Turns a message as WeChat stores it into short readable text.
//!
//! WeChat keeps a type code and a content string per message. Text is plain; media keeps only
//! a marker, since the files never leave the phone; everything else is XML. The large type codes
//! are flags in the top byte over a base type in the low two bytes, so 822083633 is type 49, an
//! app message, whose real kind is the `<type>` directly inside `<appmsg>`.

use roxmltree::{Document, Node};

/// Bump when descriptions change, so the store describes its messages again.
pub const VERSION: i64 = 5;

pub struct Input<'a> {
    pub kind: i64,
    pub is_send: bool,
    /// The chat: a username, or `…@chatroom` for a group.
    pub chat: &'a str,
    pub content: &'a str,
}

#[derive(Debug, PartialEq)]
pub struct Parsed {
    /// Who sent it, as a username. None for system notices.
    pub sender: Option<String>,
    pub text: String,
}

/// What the parser needs to know about people.
pub struct Ctx<'a> {
    /// The account's own username.
    pub me: &'a str,
    /// A display name for a username in a chat: the group nickname, else the contact's name.
    pub name: &'a dyn Fn(&str, &str) -> Option<String>,
}

impl Ctx<'_> {
    fn display(&self, chat: &str, user: &str) -> String {
        if !self.me.is_empty() && user == self.me {
            return "You".into();
        }
        (self.name)(chat, user).unwrap_or_else(|| user.to_string())
    }
}

pub fn parse(m: &Input, cx: &Ctx) -> Parsed {
    let base = m.kind & 0xffff;
    let group = m.chat.ends_with("@chatroom");
    let mut body = m.content;
    let mut sender = if base == 10000 {
        None
    } else if m.is_send {
        Some(cx.me.to_string())
    } else if group {
        None
    } else {
        Some(m.chat.to_string())
    };
    // Received group messages start with the sender's username. Voice, video and stickers
    // keep it as the first of several colon-separated fields instead.
    if group && !m.is_send && base != 10000 {
        if let Some((who, rest)) = split_prefix(body) {
            if !who.ends_with("@chatroom") {
                sender = Some(who.to_string());
            }
            body = rest;
        } else if matches!(base, 34 | 43 | 47) {
            if let Some((who, _)) = body.split_once(':') {
                if is_username(who) {
                    sender = Some(who.to_string());
                }
            }
        }
        // Pats, transfers and some files arrive without the prefix; their XML names the sender.
        if sender.is_none() {
            sender = xml_sender(body);
        }
    }
    Parsed {
        sender: sender.filter(|s| !s.is_empty()),
        text: describe(base, body, m.chat, cx, 0),
    }
}

fn xml_sender(body: &str) -> Option<String> {
    let start = body.find('<')?;
    let doc = Document::parse(body[start..].trim_end()).ok()?;
    let root = doc.root_element();
    let pat = find(root, "patMsg")
        .and_then(|p| p.descendants().rfind(|n| n.has_tag_name("fromUser")))
        .map(text_of);
    pat.or_else(|| child(root, "fromusername").map(text_of))
        .filter(|s| is_username(s) && !s.ends_with("@chatroom"))
}

/// Splits `username:\n` off the front of a message.
fn split_prefix(s: &str) -> Option<(&str, &str)> {
    let (head, rest) = s.split_once('\n')?;
    let who = head.strip_suffix(':')?;
    is_username(who).then_some((who, rest))
}

fn is_username(s: &str) -> bool {
    (2..=80).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'@' | b'.'))
}

fn describe(base: i64, body: &str, chat: &str, cx: &Ctx, depth: u8) -> String {
    match base {
        1 => body.to_string(),
        3 => "[Image]".into(),
        34 => voice(body),
        43 | 62 => "[Video]".into(),
        47 => "[Sticker]".into(),
        10000 => system(body, chat, cx),
        _ => xml(body, chat, cx, depth).unwrap_or_else(|| fallback(base, body)),
    }
}

fn fallback(base: i64, body: &str) -> String {
    let body = body.trim();
    if body.is_empty() || body.starts_with('<') {
        match base {
            42 => "[Contact card]".into(),
            48 => "[Location]".into(),
            50 => "[Call]".into(),
            _ => "[Message]".into(),
        }
    } else {
        body.to_string()
    }
}

fn voice(body: &str) -> String {
    let fields: Vec<&str> = body.trim().split(':').collect();
    let ms = (fields.len() >= 3)
        .then(|| fields[fields.len() - 2].parse::<u64>().ok())
        .flatten();
    match ms {
        Some(ms) => {
            let s = ((ms + 500) / 1000).max(1);
            if s >= 60 {
                format!("[Voice {}m {}s]", s / 60, s % 60)
            } else {
                format!("[Voice {s}s]")
            }
        }
        None => "[Voice]".into(),
    }
}

fn system(body: &str, chat: &str, cx: &Ctx) -> String {
    let t = body.trim();
    if t.starts_with('<') {
        if let Some(s) = xml(t, chat, cx, 0) {
            return s;
        }
    }
    strip_tags(t)
}

/// Any message whose content is XML.
fn xml(body: &str, chat: &str, cx: &Ctx, depth: u8) -> Option<String> {
    let start = body.find('<')?;
    let doc = Document::parse(body[start..].trim_end()).ok()?;
    let root = doc.root_element();
    Some(match root.tag_name().name() {
        "msg" => {
            if let Some(app) = child(root, "appmsg") {
                app_message(root, app, chat, cx, depth)
            } else if let Some(n) = child(root, "location") {
                location(n)
            } else if root.attribute("username").is_some() || root.attribute("nickname").is_some() {
                card(root)
            } else if child(root, "img").is_some() {
                "[Image]".into()
            } else if child(root, "videomsg").is_some() {
                "[Video]".into()
            } else if child(root, "emoji").is_some() {
                "[Sticker]".into()
            } else {
                return None;
            }
        }
        "sysmsg" => sysmsg(root, chat, cx),
        "voipmsg" => call(root),
        _ => return None,
    })
}

fn card(n: Node) -> String {
    let name = n.attribute("nickname").unwrap_or("").trim();
    let user = n.attribute("username").unwrap_or("");
    let certified = n.attribute("certflag").is_some_and(|f| f != "0");
    let label = if user.starts_with("gh_") || certified {
        "[Official account card]"
    } else {
        "[Contact card]"
    };
    join_label(label, &[name])
}

fn location(n: Node) -> String {
    let poi = n.attribute("poiname").unwrap_or("");
    let label = n.attribute("label").unwrap_or("");
    join_label("[Location]", &[poi, label])
}

fn call(root: Node) -> String {
    let what = desc(root, "msg");
    let video = desc(root, "room_type") == "0";
    let label = if video { "[Video call]" } else { "[Voice call]" };
    let what = what.strip_prefix("Duration: ").unwrap_or(&what).to_string();
    join_label(label, &[&what])
}

fn sysmsg(root: Node, chat: &str, cx: &Ctx) -> String {
    match root.attribute("type").unwrap_or("") {
        "revokemsg" => {
            let s = desc(root, "replacemsg");
            if s.is_empty() {
                "[Recalled message]".into()
            } else {
                strip_tags(&s)
            }
        }
        "pat" => {
            let s = fill_vars(&desc(root, "template"), chat, cx);
            if s.is_empty() {
                "[Pat]".into()
            } else {
                s
            }
        }
        "sysmsgtemplate" => template(root, chat, cx),
        _ => {
            let s = desc(root, "plain");
            if s.is_empty() {
                "[System message]".into()
            } else {
                strip_tags(&s)
            }
        }
    }
}

/// Fills `$name$` placeholders from the template's link list.
fn template(root: Node, chat: &str, cx: &Ctx) -> String {
    let Some(tpl) = find(root, "content_template") else {
        return "[System message]".into();
    };
    let mut text = desc(tpl, "template");
    if text.is_empty() {
        let plain = desc(tpl, "plain");
        return if plain.is_empty() { "[System message]".into() } else { strip_tags(&plain) };
    }
    if let Some(list) = child(tpl, "link_list") {
        for link in list.children().filter(|n| n.has_tag_name("link")) {
            let Some(name) = link.attribute("name") else { continue };
            let value = if link.attribute("type") == Some("link_revoke") {
                String::new()
            } else if let Some(members) = child(link, "memberlist") {
                let sep = child(link, "separator")
                    .and_then(|n| n.text())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("、");
                members
                    .children()
                    .filter(|n| n.has_tag_name("member"))
                    .map(|m| {
                        let nick = desc(m, "nickname");
                        if nick.is_empty() {
                            cx.display(chat, &desc(m, "username"))
                        } else {
                            nick
                        }
                    })
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(sep)
            } else {
                let t = desc(link, "title");
                if t.is_empty() {
                    desc(link, "plain")
                } else {
                    t
                }
            };
            text = text.replace(&format!("${name}$"), &value);
        }
    }
    squash(&strip_tags(&text))
}

/// Replaces `${username}` with names, as pat templates write them.
fn fill_vars(s: &str, chat: &str, cx: &Ctx) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let Some(j) = after.find('}') else {
            rest = after;
            break;
        };
        let key = &after[..j];
        // Keys with @ are decorations, such as a status icon after a name.
        if !key.contains('@') {
            let name = cx.display(chat, key);
            if name == "You" && !out.trim().is_empty() {
                out.push_str("you");
            } else {
                out.push_str(&name);
            }
        }
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    squash(&out).replace("You's ", "Your ").replace("you's ", "your ")
}

fn app_message(root: Node, app: Node, chat: &str, cx: &Ctx, depth: u8) -> String {
    let kind: i64 = child_text(app, "type").parse().unwrap_or(0);
    let title = clean(child_text(app, "title"));
    let des = clean(child_text(app, "des"));
    let appname = child(root, "appinfo").map(|n| desc(n, "appname")).unwrap_or_default();
    let from = |label: &str, source: &str| {
        if source.is_empty() {
            label.to_string()
        } else {
            format!("{} from {source}]", label.trim_end_matches(']'))
        }
    };
    match kind {
        1 => join_label("[Link]", &[&title, &des]),
        2 => "[Image]".into(),
        3 | 76 | 92 => {
            let song = join(&[&title, &des], " – ");
            join_label(&from("[Music]", &appname), &[&song])
        }
        4 => join_label(&from("[Video link]", &appname), &[&title, &des]),
        5 => {
            let source = desc(app, "sourcedisplayname");
            let source = if source.is_empty() { appname.clone() } else { source };
            join_label(&from("[Link]", &source), &[&title, &des])
        }
        6 => {
            let size = desc(app, "totallen").parse::<u64>().ok().filter(|n| *n > 0);
            let size = size.map(human_size).unwrap_or_default();
            join_label("[File]", &[&join(&[&percent_decode(&title), &size], ", ")])
        }
        8 => "[Sticker]".into(),
        17 => "[Live location sharing]".into(),
        19 | 40 => {
            let head = join_label("[Chat history]", &[&title]);
            if des.is_empty() {
                head
            } else {
                format!("{head}\n{des}")
            }
        }
        24 => join_label("[Note]", &[if des.is_empty() { &title } else { &des }]),
        33 | 36 => {
            let mut name = desc(app, "sourcedisplayname");
            if name.is_empty() {
                name = find(app, "weappinfo").map(|n| desc(n, "appname")).unwrap_or_default();
            }
            let label = if name.is_empty() {
                "[Mini program]".to_string()
            } else {
                format!("[Mini program {name}]")
            };
            let des = if des == name { String::new() } else { des };
            join_label(&label, &[&title, &des])
        }
        51 => {
            let feed = find(app, "finderFeed");
            let nick = feed.map(|n| desc(n, "nickname")).unwrap_or_default();
            let text = feed.map(|n| desc(n, "desc")).unwrap_or_default();
            join_label("[Channels video]", &[&join(&[&nick, &squash(&text)], ": ")])
        }
        53 => join_label("[Group solitaire]", &[&title]),
        57 => quote(app, &title, chat, cx, depth),
        62 => pats(root, chat, cx),
        63 => {
            let live = find(app, "finderLive");
            let nick = live.map(|n| desc(n, "nickname")).unwrap_or_default();
            let text = live.map(|n| desc(n, "desc")).unwrap_or_default();
            join_label("[Channels live]", &[&join(&[&nick, &text], ": ")])
        }
        87 => {
            let notice = desc(app, "textannouncement");
            join_label("[Group notice]", &[if notice.is_empty() { &title } else { &notice }])
        }
        124 => {
            let gift = desc(app, "skutitle");
            let wish = desc(app, "wishmessage");
            join_label("[Gift]", &[&gift, &wish])
        }
        2000 => transfer(app),
        2001 => red_packet(app, chat, cx),
        _ => join_label("[App message]", &[&title, &des]),
    }
}

fn quote(app: Node, reply: &str, chat: &str, cx: &Ctx, depth: u8) -> String {
    let Some(refer) = find(app, "refermsg") else {
        return reply.to_string();
    };
    if depth > 0 {
        return reply.to_string();
    }
    let who = desc(refer, "displayname");
    let from = desc(refer, "chatusr");
    let who = if !cx.me.is_empty() && from == cx.me {
        "You".to_string()
    } else if who.is_empty() {
        cx.display(chat, &from)
    } else {
        who
    };
    let kind: i64 = child_text(refer, "type").parse().unwrap_or(0);
    let content = child_text(refer, "content");
    let body = split_prefix(&content).map_or(content.as_str(), |(_, rest)| rest);
    let quoted = describe(kind & 0xffff, body, chat, cx, depth + 1);
    let quoted = truncate(&squash(&quoted), 120);
    format!("{reply}\n↳ replying to {who}: {quoted}")
}

/// One message can hold several pats in a row, one line each. WeChat spells the element both
/// `templete` and `template`.
fn pats(root: Node, chat: &str, cx: &Ctx) -> String {
    let lines: Vec<String> = root
        .descendants()
        .filter(|n| n.has_tag_name("record"))
        .filter_map(|r| {
            let t = child(r, "templete").or_else(|| child(r, "template")).map(text_of)?;
            Some(fill_vars(&t, chat, cx)).filter(|s| !s.is_empty())
        })
        .collect();
    if lines.is_empty() {
        "[Pat]".into()
    } else {
        lines.join("\n")
    }
}

fn transfer(app: Node) -> String {
    let amount = desc(app, "feedesc");
    let status = match desc(app, "paysubtype").as_str() {
        "1" => "sent",
        "3" => "accepted",
        "4" => "returned",
        _ => "",
    };
    let memo = desc(app, "pay_memo");
    let label = if amount.is_empty() {
        "[Transfer]".to_string()
    } else {
        format!("[Transfer {amount}]")
    };
    join_label(&label, &[status, &memo])
}

fn red_packet(app: Node, chat: &str, cx: &Ctx) -> String {
    let wish = desc(app, "receivertitle");
    let wish = if wish.is_empty() { desc(app, "sendertitle") } else { wish };
    if !desc(app, "newaatype").is_empty() {
        return join_label("[Group payment request]", &[&wish]);
    }
    let only = desc(app, "exclusive_recv_username");
    let label = if only.is_empty() {
        "[Red packet]".to_string()
    } else {
        format!("[Red packet for {}]", cx.display(chat, &only))
    };
    join_label(&label, &[&wish])
}

// XML helpers. Lookups never fail: a missing element reads as empty.

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.has_tag_name(name))
}

fn child_text(n: Node, name: &str) -> String {
    child(n, name).map(text_of).unwrap_or_default()
}

fn find<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.descendants().find(|c| c.has_tag_name(name))
}

/// The text of the first element named `name` anywhere under `n`.
fn desc(n: Node, name: &str) -> String {
    find(n, name).map(text_of).unwrap_or_default()
}

fn text_of(n: Node) -> String {
    let s: String = n.children().filter(|c| c.is_text()).filter_map(|c| c.text()).collect();
    s.trim().to_string()
}

/// Drops the placeholder WeChat writes for clients too old to show a message.
fn clean(s: String) -> String {
    let lower = s.to_lowercase();
    if lower.contains("not support") || lower.contains("update to the latest") || s.contains("不支持")
    {
        String::new()
    } else {
        s
    }
}

fn join(parts: &[&str], sep: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for p in parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out.join(sep)
}

fn join_label(label: &str, parts: &[&str]) -> String {
    let rest = join(parts, " — ");
    if rest.is_empty() {
        label.to_string()
    } else {
        format!("{label} {rest}")
    }
}

/// Removes markup such as `<a href=…>name</a>`, keeping the text, and decodes entities.
fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let tag_like = after
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '/' || c == '_');
        match (tag_like, after.find('>')) {
            (true, Some(j)) if !after[..j].contains('<') => rest = &after[j + 1..],
            _ => {
                out.push('<');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
        .trim()
        .to_string()
}

/// Collapses runs of spaces, keeping line breaks.
fn squash(s: &str) -> String {
    s.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn truncate(s: &str, max: usize) -> String {
    let one_line = s.replace('\n', " ");
    if one_line.chars().count() <= max {
        one_line
    } else {
        let cut: String = one_line.chars().take(max).collect();
        format!("{cut}…")
    }
}

/// Decodes names like `%E7%94%BB.png`, which some apps send. Anything else stays as it is.
fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn human_size(n: u64) -> String {
    const KB: f64 = 1024.0;
    let n = n as f64;
    if n < KB * KB {
        format!("{} KB", (n / KB).round().max(1.0))
    } else if n < KB * KB * KB {
        format!("{:.1} MB", n / KB / KB)
    } else {
        format!("{:.1} GB", n / KB / KB / KB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(_chat: &str, user: &str) -> Option<String> {
        match user {
            "wxid_alice" => Some("Alice".into()),
            "wxid_bob" => Some("Bob".into()),
            _ => None,
        }
    }

    fn run(kind: i64, is_send: bool, chat: &str, content: &str) -> Parsed {
        let cx = Ctx { me: "wxid_me", name: &names };
        parse(&Input { kind, is_send, chat, content }, &cx)
    }

    const ROOM: &str = "123@chatroom";

    #[test]
    fn text_and_senders() {
        let p = run(1, false, ROOM, "wxid_alice:\nhello");
        assert_eq!(p.sender.as_deref(), Some("wxid_alice"));
        assert_eq!(p.text, "hello");
        let p = run(1, true, ROOM, "hi all");
        assert_eq!(p.sender.as_deref(), Some("wxid_me"));
        let p = run(1, false, "wxid_bob", "yo");
        assert_eq!(p.sender.as_deref(), Some("wxid_bob"));
        // Sent text that only looks like a prefix stays whole.
        assert_eq!(run(1, true, ROOM, "note:\nkeep").text, "note:\nkeep");
    }

    #[test]
    fn media() {
        let p = run(34, false, ROOM, "wxid_alice:2020:0\n");
        assert_eq!((p.sender.as_deref(), p.text.as_str()), (Some("wxid_alice"), "[Voice 2s]"));
        assert_eq!(run(34, false, "wxid_bob", "wxid_bob:65400:0").text, "[Voice 1m 5s]");
        assert_eq!(run(43, false, ROOM, "wxid_alice:0:0").text, "[Video]");
        assert_eq!(run(47, true, ROOM, "wxid_me:0:1:abc::0").text, "[Sticker]");
        let img = "wxid_alice:\n<?xml version=\"1.0\"?>\n<msg><img aeskey=\"x\" /></msg>";
        assert_eq!(run(3, false, ROOM, img).text, "[Image]");
    }

    #[test]
    fn location_card_call() {
        let loc = "wxid_alice:\n<msg>\n<location x=\"1\" y=\"2\" label=\"Some street 5\" poiname=\"A garden\" />\n</msg>";
        assert_eq!(run(48, false, ROOM, loc).text, "[Location] A garden — Some street 5");
        let card = "<?xml version=\"1.0\"?>\n<msg username=\"v3_x@stranger\" nickname=\"Carol\" certflag=\"0\" />";
        assert_eq!(run(42, false, "wxid_bob", card).text, "[Contact card] Carol");
        let call = "<voipmsg type=\"VoIPBubbleMsg\"><VoIPBubbleMsg><msg><![CDATA[Duration: 00:48]]></msg><room_type>1</room_type></VoIPBubbleMsg></voipmsg>";
        assert_eq!(run(50, false, "wxid_bob", call).text, "[Voice call] 00:48");
        let call = call.replace("Duration: 00:48", "Declined").replace("<room_type>1", "<room_type>0");
        assert_eq!(run(50, true, "wxid_bob", &call).text, "[Video call] Declined");
    }

    #[test]
    fn system_messages() {
        let p = run(10000, false, ROOM, "\"Alice\" recalled a message");
        assert_eq!((p.sender, p.text.as_str()), (None, "\"Alice\" recalled a message"));
        let pin = "\"<a href=\"macweixin://contact/wxid_alice\">Alice</a>\"stickied a message on top";
        assert_eq!(run(10000, false, ROOM, pin).text, "\"Alice\"stickied a message on top");
        let split = "Bob has paid the <_wc_custom_link_ color=\"#x\" href=\"y\">Split Bill</_wc_custom_link_>";
        assert_eq!(run(10000, false, ROOM, split).text, "Bob has paid the Split Bill");
        let invite = "123@chatroom:\n<sysmsg type=\"sysmsgtemplate\"><sysmsgtemplate><content_template type=\"tmpl_type_profile\"><plain></plain><template><![CDATA[$username$ invited $names$ to the group chat]]></template><link_list><link name=\"username\" type=\"link_profile\"><memberlist><member><username>wxid_alice</username><nickname>Alice</nickname></member></memberlist></link><link name=\"names\" type=\"link_profile\"><memberlist><member><username>wxid_c</username><nickname>Carol</nickname></member><member><username>wxid_d</username><nickname>Dan</nickname></member></memberlist><separator>、</separator></link></link_list></content_template></sysmsgtemplate></sysmsg>";
        let p = run(570425393, false, ROOM, invite);
        assert_eq!((p.sender, p.text.as_str()), (None, "Alice invited Carol、Dan to the group chat"));
    }

    fn app(inner: &str) -> String {
        format!("wxid_alice:\n<?xml version=\"1.0\"?>\n<msg><appmsg appid=\"\" sdkver=\"0\">{inner}</appmsg><fromusername>wxid_alice</fromusername><appinfo><version>1</version><appname>QQ音乐</appname></appinfo></msg>")
    }

    #[test]
    fn app_messages() {
        let link = app("<title>Headline</title><des>Summary</des><type>5</type><sourcedisplayname>A paper</sourcedisplayname>");
        assert_eq!(run(49, false, ROOM, &link).text, "[Link from A paper] Headline — Summary");
        let file = app("<title>Report.pdf</title><type>6</type><appattach><totallen>59485</totallen></appattach>");
        assert_eq!(run(1090519089, false, ROOM, &file).text, "[File] Report.pdf, 58 KB");
        let encoded = app("<title>%E7%94%BB_1.png</title><type>6</type>");
        assert_eq!(run(49, false, ROOM, &encoded).text, "[File] 画_1.png");
        let odd = app("<title>100%_done%zz.txt</title><type>6</type>");
        assert_eq!(run(49, false, ROOM, &odd).text, "[File] 100%_done%zz.txt");
        let mini = app("<title>Signup form</title><des>腾讯文档</des><type>33</type><sourcedisplayname>腾讯文档</sourcedisplayname><weappinfo><type>3</type></weappinfo>");
        assert_eq!(run(49, false, ROOM, &mini).text, "[Mini program 腾讯文档] Signup form");
        let song = app("<title>Only Us</title><des>Laura Dreyfuss</des><type>76</type>");
        assert_eq!(run(1040187441, false, ROOM, &song).text, "[Music from QQ音乐] Only Us – Laura Dreyfuss");
        let feed = app("<title>Your current WeChat version does not support this content.</title><type>51</type><finderFeed><nickname>A channel</nickname><desc>Some clip</desc></finderFeed>");
        assert_eq!(run(754974769, false, ROOM, &feed).text, "[Channels video] A channel: Some clip");
        let notice = app("<type>87</type><textannouncement>Meeting Friday</textannouncement>");
        assert_eq!(run(1107296305, false, ROOM, &notice).text, "[Group notice] Meeting Friday");
        let gift = app("<title>微信礼物</title><type>124</type><skutitle>Iced tea</skutitle><wishmessage>Cheers</wishmessage>");
        assert_eq!(run(-2113929167, false, ROOM, &gift).text, "[Gift] Iced tea — Cheers");
        let live = "wxid_alice:\n<msg><appmsg appid=\"\" sdkver=\"0\"><type>17</type><title>Location sharing...</title></appmsg></msg>";
        assert_eq!(run(-1879048186, false, ROOM, live).text, "[Live location sharing]");
        // The first <type> inside appmsg can belong to a nested element.
        let nested = app("<title>Form</title><weappinfo><type>2</type></weappinfo><type>33</type>");
        assert_eq!(run(49, false, ROOM, &nested).text, "[Mini program] Form");
        assert_eq!(run(49, false, ROOM, &app("<title>Odd</title><type>999</type>")).text, "[App message] Odd");
    }

    #[test]
    fn quotes_pats_money() {
        let quote = app("<title>Agreed</title><type>57</type><refermsg><type>1</type><chatusr>wxid_bob</chatusr><displayname>Bob</displayname><content>wxid_bob:\nLet's meet at 5</content></refermsg>");
        let p = run(822083633, false, ROOM, &quote);
        assert_eq!(p.text, "Agreed\n↳ replying to Bob: Let's meet at 5");
        let quoted_file = "&lt;msg&gt;&lt;appmsg&gt;&lt;title&gt;Plan.pdf&lt;/title&gt;&lt;type&gt;6&lt;/type&gt;&lt;/appmsg&gt;&lt;/msg&gt;";
        let quote = app(&format!("<title>Got it</title><type>57</type><refermsg><type>49</type><chatusr>wxid_bob</chatusr><content>{quoted_file}</content></refermsg>"));
        assert_eq!(run(822083633, false, ROOM, &quote).text, "Got it\n↳ replying to Bob: [File] Plan.pdf");
        let mine = app("<title>Yes</title><type>57</type><refermsg><type>1</type><chatusr>wxid_me</chatusr><displayname>Nick</displayname><content>Plan?</content></refermsg>");
        assert_eq!(run(822083633, false, ROOM, &mine).text, "Yes\n↳ replying to You: Plan?");
        let pat = app("<type>62</type><patMsg><records><record><templete><![CDATA[${wxid_me}${wxid_me@textstatusicon} tickled ${wxid_alice}]]></templete></record></records></patMsg>");
        assert_eq!(run(922746929, false, ROOM, &pat).text, "You tickled Alice");
        let pat = pat.replace("${wxid_me}${wxid_me@textstatusicon} tickled ${wxid_alice}", "${wxid_alice} tickled ${wxid_me}");
        assert_eq!(run(922746929, false, ROOM, &pat).text, "Alice tickled you");
        let head = pat.replace("tickled ${wxid_me}", "tickled ${wxid_me}'s head");
        assert_eq!(run(922746929, false, ROOM, &head).text, "Alice tickled your head");
        // Several pats in one message, the newer spelling, and the sender from the XML.
        let two = "<msg><appmsg><title>x</title><type>62</type><patMsg><records><record><fromUser>wxid_alice</fromUser><template><![CDATA[${wxid_alice} tickled ${wxid_bob}'s head]]></template></record><record><fromUser>wxid_bob</fromUser><template><![CDATA[${wxid_bob} tickled ${wxid_alice}]]></template></record></records></patMsg></appmsg></msg>";
        let p = run(922746929, false, ROOM, two);
        assert_eq!(p.text, "Alice tickled Bob's head\nBob tickled Alice");
        assert_eq!(p.sender.as_deref(), Some("wxid_bob"));
        let file = "<?xml version=\"1.0\"?>\n<msg><appmsg><title>a.pdf</title><type>6</type></appmsg><fromusername>wxid_alice</fromusername></msg>";
        assert_eq!(run(1090519089, false, ROOM, file).sender.as_deref(), Some("wxid_alice"));
        let transfer = app("<title>微信转账</title><type>2000</type><wcpayinfo><paysubtype>3</paysubtype><feedesc><![CDATA[￥6.80]]></feedesc></wcpayinfo>");
        assert_eq!(run(419430449, false, ROOM, &transfer).text, "[Transfer ￥6.80] accepted");
        let packet = app("<title>微信红包</title><type>2001</type><wcpayinfo><receivertitle><![CDATA[Happy new year]]></receivertitle></wcpayinfo>");
        assert_eq!(run(436207665, false, ROOM, &packet).text, "[Red packet] Happy new year");
        let aa = app("<type>2001</type><wcpayinfo><receivertitle>Photos, 10 each</receivertitle><newaatype>2</newaatype></wcpayinfo>");
        assert_eq!(run(436207665, false, ROOM, &aa).text, "[Group payment request] Photos, 10 each");
    }

    #[test]
    fn broken_xml_never_panics() {
        assert_eq!(run(49, false, ROOM, "wxid_alice:\n<msg><appmsg>").text, "[Message]");
        assert_eq!(run(48, false, ROOM, "<msg").text, "[Location]");
        assert_eq!(run(10000, false, ROOM, "").text, "");
    }
}
