use super::*;
use crate::api::group_meta::ReplyPolicy;
use crate::prompt::{Element, NoteKind, Tag};
use serde_json::json;

/// `text` as the fake agents log a prompt holding it (a JSON string), for looking it up in `prompts.jsonl`.
fn logged(text: &str) -> String {
    let json = serde_json::to_string(text).expect("a string");
    json[1..json.len() - 1].to_owned()
}

/// How a room line by `from` that says `text` is logged, past its id.
fn room_line(from: &str, text: &str) -> String {
    logged(&format!("from=\"{from}\">\n{text}"))
}

pub(super) fn bot(id: &str, name: &str) -> BotConfig {
    serde_json::from_value(json!({"id": id, "name": name, "backend": "claude", "cwd": "/tmp"})).expect("valid bot")
}

fn said(text: &str) -> Entry {
    Entry {
        id: "e".into(),
        seq: 1,
        bot_id: "g".into(),
        rev: 1,
        kind: "user".into(),
        turn: 1,
        data: json!({"text": text}),
        created_at: 0,
        updated_at: 0,
    }
}

fn admitted(members: &[GroupMember], messages: &[Entry], admin: &str, use_default: bool) -> Vec<Entry> {
    messages
        .iter()
        .cloned()
        .map(|mut entry| {
            let kind = if entry.kind == "agent" { EntryKind::Agent } else { EntryKind::User };
            entry.data["route"] = json!(route::admit(members, kind, &entry.data, admin, use_default));
            entry
        })
        .collect()
}

// Unit fixtures cross the same admission boundary as Hub writes; production never rescans saved text.
fn responders<'a>(
    members: &'a [GroupMember],
    messages: &[Entry],
    policy: ReplyPolicy,
    admin: &str,
) -> Vec<&'a GroupMember> {
    super::responders(members, &admitted(members, messages, admin, policy != ReplyPolicy::Mention), policy, admin)
}
fn cited<'a>(members: &'a [GroupMember], messages: &[Entry], asked: &HashMap<String, i64>) -> Vec<&'a GroupMember> {
    super::cited(members, &admitted(members, messages, "", false), asked)
}
fn speakers<'a>(
    members: &'a [GroupMember],
    messages: &[Entry],
    late: Option<&[Entry]>,
    round: usize,
    asked: &HashMap<String, i64>,
    policy: ReplyPolicy,
    admin: &str,
) -> Vec<&'a GroupMember> {
    let messages = admitted(members, messages, admin, policy != ReplyPolicy::Mention);
    let late = late.map(|late| admitted(members, late, admin, false));
    super::speakers(members, &messages, late.as_deref(), round, asked, policy, admin)
}

#[test]
fn mentions_pick_responders_and_no_mention_means_default() {
    let members = [
        GroupMember::local(bot("a", "Alice Chen")),
        GroupMember::local(bot("b", "Bob")),
        GroupMember::local(bot("c", "尼采課")),
    ];
    let ids = |m: &[GroupMember], text: &str| -> Vec<String> {
        responders(m, &[said(text)], ReplyPolicy::Auto, "").into_iter().map(|b| b.id.clone()).collect()
    };
    assert_eq!(ids(&members, "hi all"), ["a"]);
    assert_eq!(ids(&members, "@bob can you look"), ["b"]);
    assert_eq!(ids(&members, "@alicechen and @Alice"), ["a"]);
    assert_eq!(ids(&members, "@尼采課幫我整理"), ["c"], "CJK names can run into the message");
    assert!(ids(&members, "@bobby?").is_empty(), "a longer absent handle must not broadcast");
    assert_eq!(
        ids(&members, "@missing please help"),
        Vec::<String>::new(),
        "an absent explicit target is not a broadcast fallback"
    );
    assert_eq!(ids(&members, "@all go"), ["a", "b", "c"]);
    assert_eq!(ids(&members, "@bob/workspace.rs"), ["a"], "a file path isn't a mention");
    assert_eq!(ids(&members, "@bob.md"), ["a"], "a file extension isn't a mention");
    assert_eq!(ids(&members, "@all/index.ts"), ["a"], "a file path isn't @all");
    assert_eq!(ids(&members, "@all.json"), ["a"], "a file extension isn't @all");
    assert_eq!(ids(&members, "mail alice@example.com"), ["a"], "an email address isn't a directed mention");
    assert_eq!(ids(&members, "@Bob."), ["b"], "sentence punctuation still mentions");
    assert_eq!(ids(&members, "@Bob，"), ["b"], "CJK punctuation still mentions");
    assert_eq!(ids(&members, "@Alice Chen please review"), ["a"], "full display names with spaces route");
    assert_eq!(ids(&members, "@尼采課幫我整理"), ["c"], "CJK adjacency routes without a whitespace boundary");

    assert_eq!(ids(&members, "@Bob:"), ["b"], "a colon still mentions");
    assert_eq!(ids(&members, "@all!"), ["a", "b", "c"], "punctuation after @all still broadcasts");
    assert!(unmatched_text_mentions(&members, "@Alice Chen, please @尼采課幫我整理").is_empty());
    assert_eq!(unmatched_text_mentions(&members, "hello @missing please"), ["missing"]);
    assert!(unmatched_text_mentions(&members, "mail alice@example.com; file @Bob.md and @bob/workspace.rs").is_empty());
    let mut reply = said("why?");
    reply.data["replyTo"] = json!({"id": "x", "author": "b", "text": "done"});
    let replied: Vec<String> =
        responders(&members, &[reply], ReplyPolicy::Auto, "").into_iter().map(|b| b.id.clone()).collect();
    assert_eq!(replied, ["a"], "a quote reply does not explicitly reactivate its author");
}

#[test]
fn reply_policy_narrows_only_the_broadcast_fallback() {
    let members = [
        GroupMember::local(bot("a", "Alice")),
        GroupMember::local(bot("b", "Bob")),
        GroupMember::local(bot("c", "Cara")),
    ];
    let named_two = {
        let mut entry = said("@Alice @cara");
        entry.data["mentions"] = json!(["a", "c"]);
        entry.data["directed"] = json!(true);
        entry
    };
    let ids = |messages: &[Entry], policy: ReplyPolicy, admin: &str| -> Vec<String> {
        responders(&members, messages, policy, admin).into_iter().map(|m| m.id.clone()).collect()
    };
    let broadcast = [said("hi everyone")];
    let named = [said("@bob check")];
    // Auto keeps the existing broadcast and mention behavior.
    assert_eq!(ids(&broadcast, ReplyPolicy::Auto, "b"), ["b"]);
    assert_eq!(ids(&named, ReplyPolicy::Auto, "b"), ["b"]);
    // Admin moderates: an unnamed message goes to the chosen admin; a named one still goes to who was named.
    assert_eq!(ids(&broadcast, ReplyPolicy::Admin, "b"), ["b"], "the admin answers the room");
    assert_eq!(ids(&broadcast, ReplyPolicy::Admin, ""), ["a"], "no admin keeps auto");
    assert_eq!(ids(&broadcast, ReplyPolicy::Admin, "outsider"), ["a"], "an unknown admin keeps auto");
    assert_eq!(ids(&named, ReplyPolicy::Admin, "b"), ["b"]);
    // Mentions only: a broadcast asks nobody; mentions still pick their targets.
    assert_eq!(ids(&broadcast, ReplyPolicy::Mention, "b"), Vec::<String>::new());
    assert_eq!(ids(&named, ReplyPolicy::Mention, "b"), ["b"]);
    assert_eq!(ids(&[named_two], ReplyPolicy::Mention, ""), ["a", "c"]);
}

#[test]
fn later_rounds_ask_only_the_members_another_member_mentioned() {
    let members = [
        GroupMember::local(bot("a", "Alice")),
        GroupMember::local(bot("b", "Bob")),
        GroupMember::local(bot("c", "Cara")),
    ];
    let by = |author: &str, text: &str, seq: i64| Entry {
        seq,
        kind: "agent".into(),
        data: json!({"text": text, "author": author}),
        ..said(text)
    };
    let asked_ids = |messages: &[Entry], asked: &[(&str, i64)]| -> Vec<String> {
        let asked = asked.iter().map(|(id, seq)| ((*id).to_owned(), *seq)).collect();
        cited(&members, messages, &asked).into_iter().map(|b| b.id.clone()).collect()
    };
    let ids = |messages: &[Entry]| asked_ids(messages, &[]);
    assert_eq!(ids(&[said("hi all"), by("a", "done", 2)]), Vec::<String>::new(), "nobody named: the room turn ends");
    let named = [said("hi"), by("a", "@bob check", 2)];
    assert_eq!(asked_ids(&named, &[("b", 2)]), Vec::<String>::new(), "Bob saw it and passed");
    assert_eq!(asked_ids(&named, &[("b", 1)]), ["b"], "Bob was asked before he was named");
    assert_eq!(ids(&[said("hi"), by("a", "@bob can you check?", 2)]), ["b"]);
    assert_eq!(
        ids(&[said("hi"), by("a", "@bob check", 2), by("b", "checked", 3)]),
        Vec::<String>::new(),
        "Bob already answered"
    );
    assert_eq!(ids(&[said("hi"), by("a", "@bob check", 2), by("b", "ok", 3), by("c", "@bob again", 4)]), ["b"]);
    assert_eq!(ids(&[said("hi"), by("a", "@alice @all over to you", 2)]), ["b", "c"], "not yourself");
    assert_eq!(
        ids(&[said("@cara look"), by("a", "ok", 2)]),
        Vec::<String>::new(),
        "the user's mentions pick the first round"
    );
    let late_turn = |late: &[Entry]| -> Vec<String> {
        let first = speakers(&members, &[said("@cara look")], Some(late), 0, &HashMap::new(), ReplyPolicy::Auto, "");
        first.into_iter().map(|b| b.id.clone()).collect()
    };
    assert_eq!(
        late_turn(&[by("a", "@bob check", 2)]),
        ["b"],
        "a late turn asks who the late answer names, from round 0"
    );
}

use crate::api::devices::Caller;
use crate::hub::BotStatus;
use std::path::PathBuf;
use std::time::Duration;

/// How long a step may take before the test calls it stuck. Generous: fixture agents start as
/// real processes, and a busy CI runner (Windows above all) can take seconds to start one.
const WAIT: Duration = Duration::from_secs(30);

/// A host with agent bots (the scripted fixture agent) and a group of them all.
struct Room {
    hub: Arc<Hub>,
    dir: PathBuf,
    group: String,
}

impl Room {
    /// Bots `a` and `b`.
    fn new() -> Self {
        Self::with(&["a", "b"])
    }

    fn with(ids: &[&str]) -> Self {
        let dir = std::env::temp_dir().join(format!("codync-group-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("test.db")).unwrap();
        let agent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team_agent.py");
        for &id in ids {
            let cwd = dir.join(id);
            std::fs::create_dir_all(&cwd).unwrap();
            let cfg: BotConfig = serde_json::from_value(json!({
                "id": id, "name": id, "backend": "fixture", "cwd": cwd,
                "command": codync_agent::shell::python(&agent), "notify": false,
            }))
            .unwrap();
            store.save_bot(&cfg).unwrap();
        }
        let hub = Hub::with_plugins_root(
            store,
            "test-host".into(),
            crate::remote::identity::Identity::load_or_create(&dir).unwrap(),
            "test-token".into(),
            0,
            dir.join("plugins"),
        );
        hub.start().unwrap();
        // `a` twice: the roster deduplicates.
        let members = [ids, &["a"]].concat();
        let group = hub
            .create_bot(
                serde_json::from_value(
                    json!({"id": "", "kind": "group", "name": "Crew", "description": "Ship the release", "members": members}),
                )
                .unwrap(),
            )
            .unwrap();
        let group = group["id"].as_str().unwrap().to_owned();
        hub.store.kv_set(&format!("group_meta:{group}"), &json!({"maxConcurrency": 1}).to_string()).unwrap();
        Self { hub, dir, group }
    }

    async fn send(&self, text: &str, reply_to: Option<&str>) -> Entry {
        let sent = crate::api::dispatch(
            &self.hub,
            &Caller::Local,
            "send",
            json!({"botId": self.group, "text": text, "replyTo": reply_to}),
        )
        .await
        .unwrap();
        serde_json::from_value::<Value>(sent["entry"].clone())
            .ok()
            .and_then(|e| self.hub.store.entry(e["id"].as_str()?))
            .unwrap()
    }

    fn replies(&self, lane: &Lane) -> Vec<(String, String)> {
        self.hub
            .store
            .messages_after(lane, 0, 100)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "agent")
            .map(|e| (e.data["author"].as_str().unwrap().to_owned(), e.data["text"].as_str().unwrap().to_owned()))
            .collect()
    }

    async fn until(&self, done: impl Fn() -> bool, what: &str) {
        tokio::time::timeout(WAIT, async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect(what);
    }

    fn asked(&self, bot: &str) -> bool {
        self.dir.join(bot).join("prompts.jsonl").exists()
    }

    async fn settle(&self) {
        tokio::time::timeout(WAIT, async {
            loop {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let idle = self.all_ids().iter().all(|b| self.hub.runtime(b).status == BotStatus::Idle);
                if idle && self.hub.bots_json(0).unwrap().iter().all(|b| b["status"] == "idle") {
                    break;
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            let rts: Vec<_> = self.all_ids().iter().map(|b| (b.clone(), self.hub.runtime(b).status)).collect();
            let bots: Vec<_> =
                self.hub.bots_json(0).unwrap().iter().map(|b| (b["id"].clone(), b["status"].clone())).collect();
            panic!("room settles: {rts:?} {bots:?}")
        });
    }

    fn all_ids(&self) -> Vec<String> {
        self.member_ids().into_iter().flat_map(|b| [b.clone(), self.thread(&b)]).collect()
    }

    fn member_ids(&self) -> Vec<String> {
        self.hub.store.bot(&self.group).unwrap().unwrap().config.members
    }

    fn notices(&self, lane: &Lane) -> Vec<String> {
        self.hub
            .store
            .history(&lane.chat, i64::MAX, 100)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "notice")
            .map(|e| e.data["text"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    /// `member`'s group chat in the group.
    fn thread(&self, member: &str) -> String {
        chats::id(&self.group, member)
    }

    async fn shutdown(self) {
        self.hub.shutdown().await;
        let _ = std::fs::remove_dir_all(self.dir);
    }
}

#[test]
fn hard_safety_cap_notice_distinguishes_round_and_reply_limits() {
    let dir = std::env::temp_dir().join(format!("codync-safety-cap-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = Hub::new(
        Store::open(&dir.join("test.db")).unwrap(),
        "test-host".into(),
        crate::remote::identity::Identity::load_or_create(&dir).unwrap(),
        "test-token".into(),
        0,
    );
    let mut last_id = None;
    let lane = Lane::main("g");
    for kind in ["rounds", "replies"] {
        safety_capped(&hub, "g", &lane, kind, MAX_SAFETY_CEILING, &["b".to_owned()]);
        let last = hub
            .store
            .history("g", i64::MAX, 100)
            .unwrap()
            .into_iter()
            .filter(|entry| last_id.as_ref().is_none_or(|id| *id != entry.id))
            .find(|entry| entry.kind == "notice" && entry.data["safetyCap"] == true)
            .expect("cap notice");
        assert_eq!(last.data["kind"], kind);
        assert_eq!(last.data["at"], MAX_SAFETY_CEILING);
        assert!(last.data["text"].as_str().unwrap().contains("安全上限"));
        last_id = Some(last.id);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn route_admission_recovers_claims_and_never_reactivates_replays() {
    let room = Room::new();
    let lane = Lane::main(&room.group);
    let cfg = group(&room.hub, &room.group).unwrap();
    let entry = crate::chat::messages::save(&room.hub, &cfg, json!({"text": "@b recover"})).unwrap();
    room.hub
        .edit_entry(&entry.id, |entry| {
            entry.data["routeDispatch"] = json!("claimed");
            Ok(true)
        })
        .unwrap();
    dispatch_sent(&room.hub, &cfg, lane.clone(), &entry.id);
    room.until(|| room.asked("b"), "recovered owner receives prompt").await;
    room.settle().await;
    let count = || std::fs::read_to_string(room.dir.join("b/prompts.jsonl")).unwrap().lines().count();
    assert_eq!(count(), 1);
    let before = room.hub.store.entry(&entry.id).unwrap().rev;
    dispatch_sent(&room.hub, &cfg, lane.clone(), &entry.id);
    room.settle().await;
    assert_eq!(count(), 1, "replay does not wake the actor twice");
    assert_eq!(room.hub.store.entry(&entry.id).unwrap().rev, before);
    assert!(!room.hub.groups.is_running(&room.group));
    assert!(admit_dispatch(&room.hub, "missing-entry", || panic!("not durable")).is_none());
    room.shutdown().await;
}

#[tokio::test]
async fn prompt_rules_are_shared_and_context_is_delta_only_until_fresh() {
    let room = Room::new();
    let lane = Lane::main(&room.group);
    let cfg = group(&room.hub, &room.group).unwrap();
    let roster = members(&room.hub, &cfg);
    let prompt =
        |me: &GroupMember, fresh| member_prompt(&room.hub, &cfg, &roster, me, &lane, fresh, None, None, None).unwrap();
    let (a, context) = prompt(&roster[0], true);
    let (b, _) = prompt(&roster[1], true);
    let recipient = "kind=\"group_recipient\"";
    assert_eq!(a.split(recipient).next(), b.split(recipient).next(), "cacheable prefix is recipient-independent");
    assert_ne!(a, b);
    assert!(prompt(&roster[0], false).0.contains("kind=\"members\""), "building a prompt does not acknowledge it");
    prompt_state::remember(&room.hub, &context).unwrap();
    let (next, context) = prompt(&roster[0], false);
    assert!(next.contains("Room context unchanged"));
    assert!(!next.contains("kind=\"members\""));
    assert!(prompt(&roster[0], true).0.contains("kind=\"members\""));
    room.hub
        .store
        .kv_set(
            &format!("group_kanban:{}", cfg.id),
            &json!({"goal":"new goal", "announcement":"ship today"}).to_string(),
        )
        .unwrap();
    prompt_state::remember(&room.hub, &context).unwrap();
    let (changed, _) = prompt(&roster[0], false);
    assert!(changed.contains("ship today"), "acknowledgment cannot absorb changes made after prompt construction");
    assert!(!changed.contains("kind=\"members\""));
    room.shutdown().await;
}

#[tokio::test]
async fn absent_text_mention_is_visible_and_does_not_broadcast_or_fallback_to_admin() {
    let room = Room::new();
    let lane = Lane::main(&room.group);
    room.hub
        .store
        .kv_set(&format!("group_meta:{}", room.group), &json!({"replyPolicy": "admin", "adminId": "a"}).to_string())
        .unwrap();
    room.send("请 @missing 帮忙", None).await;
    room.settle().await;
    assert!(
        room.replies(&lane).is_empty(),
        "an absent explicit mention cannot silently broadcast or fall back to admin"
    );
    let notices: Vec<_> = room
        .hub
        .store
        .history(&room.group, i64::MAX, 100)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "notice")
        .collect();
    assert_eq!(notices.len(), 1, "one notice per triggering entry");
    assert!(notices[0].data["text"].as_str().unwrap().contains("提及无法匹配"));
    assert!(!room.asked("a") && !room.asked("b"));
    room.shutdown().await;
}

#[tokio::test]
async fn absent_text_mention_with_mention_policy_has_one_notice() {
    let room = Room::new();
    room.hub
        .store
        .kv_set(&format!("group_meta:{}", room.group), &json!({"replyPolicy": "mention"}).to_string())
        .unwrap();
    room.send("@missing please help", None).await;
    room.settle().await;
    let notices: Vec<_> = room
        .hub
        .store
        .history(&room.group, i64::MAX, 100)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.kind == "notice")
        .collect();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].data["text"].as_str().unwrap().contains("提及无法匹配"));
    room.shutdown().await;
}

#[tokio::test]
async fn room_turns_follow_mentions_and_end_when_everyone_passes() {
    let room = Room::new();
    let row = room.hub.store.bot(&room.group).unwrap().unwrap();
    assert_eq!(row.config.members, ["a", "b"], "members are deduplicated");
    let again = room
        .hub
        .create_bot(
            serde_json::from_value(json!({"id": "", "kind": "group", "name": "Dup", "members": ["b", "a"]})).unwrap(),
        )
        .unwrap();
    assert_eq!(again["id"], room.group, "the same bots reopen their group");

    let main = Lane::main(&room.group);
    room.send("hello everyone", None).await;
    room.settle().await;
    // No mentions: only the default member answers, with no second round.
    assert_eq!(room.replies(&main), [("a".to_owned(), "reply: group".to_owned())]);
    let prompts = |bot: &str| std::fs::read_to_string(room.dir.join(bot).join("prompts.jsonl")).unwrap_or_default();
    assert_eq!((prompts("a").lines().count(), prompts("b").lines().count()), (1, 0));

    room.send("@b your turn", None).await;
    room.settle().await;
    assert_eq!(room.replies(&main).last().unwrap().0, "b", "only the mentioned bot answers");
    assert_eq!(room.replies(&main).len(), 2);
    let listed = room.hub.bot_value_for_test(&room.group);
    assert_eq!(listed["lastMessage"], "b: reply: group");

    // A member brings a teammate into the next round by naming it.
    room.send("@a PING", None).await;
    room.settle().await;
    assert_eq!(room.replies(&main).last().unwrap(), &("a".to_owned(), "@b over to you".to_owned()));
    assert!(
        prompts("b").lines().last().unwrap().contains(&room_line("a", "@b over to you")),
        "b is asked in round two"
    );
    assert_eq!(prompts("b").lines().count(), 2);
    let prompts = prompts("a");
    assert!(prompts.contains("Ship the release) with the user"), "members are told what the room is for: {prompts}");
    // The members' own chats stay private: the room's entries live in the group.
    assert!(room.hub.store.messages_after(&Lane::main("a"), 0, 100).unwrap().is_empty());
    room.shutdown().await;
}

#[tokio::test]
async fn a_skill_command_reaches_the_members_that_have_the_skill_on() {
    let room = Room::new();
    let pdf = json!([{"id": "pdf", "name": "PDF", "description": "", "source": "custom"}]);
    room.hub.store.kv_set("skills", &pdf.to_string()).unwrap();
    let mut a = room.hub.store.bot("a").unwrap().unwrap().config;
    a.skills = vec!["pdf".into()];
    room.hub.store.save_bot(&a).unwrap();
    let group = room.hub.store.bot(&room.group).unwrap().unwrap().config;
    assert_eq!(members_skills(&room.hub, &group), ["pdf"], "the skills the room's messages can ask for");

    room.send("/pdf merge these @a @b", None).await;
    room.settle().await;
    let prompts = |id: &str| std::fs::read_to_string(room.dir.join(id).join("prompts.jsonl")).unwrap();
    let picked = room_line("user", &format!("{}\nThe user picked the \"PDF\" skill", NoteKind::Skill.open()));
    assert!(prompts("a").contains(&picked), "{}", prompts("a"));
    assert!(
        prompts("b").contains(&room_line("user", "/pdf merge these @a @b")),
        "a member without it reads what was typed: {}",
        prompts("b")
    );
    room.shutdown().await;
}

#[tokio::test]
async fn a_side_question_conclusion_reaches_the_room_without_an_entry() {
    let room = Room::new();
    let id = "side-ask:room-conclusion";
    let sent = crate::api::dispatch(
        &room.hub,
        &Caller::Local,
        "send",
        json!({"botId": room.group, "text": "", "replyTo": id, "sideConclusion": "Use plan B"}),
    )
    .await
    .unwrap();
    let entry = room.hub.store.entry(sent["entry"]["id"].as_str().unwrap()).unwrap();
    assert_eq!(entry.data["text"], "");
    assert_eq!(entry.data["replyTo"], json!({"id": id, "author": "side-ask", "text": "Use plan B", "sideAsk": true}));
    room.settle().await;
    let prompts = |id: &str| std::fs::read_to_string(room.dir.join(id).join("prompts.jsonl")).unwrap();
    assert!(
        prompts("a").contains(&room_line(
            "user",
            &Element::new(Tag::ReplyingTo).ours("Brought back from a side question:").data("Use plan B").to_string()
        )),
        "the room line carries the side conclusion: {}",
        prompts("a")
    );
    room.shutdown().await;
}

#[tokio::test]
async fn replies_quote_the_message_they_answer() {
    let room = Room::new();
    let main = Lane::main(&room.group);
    room.send("@a start here", None).await;
    room.settle().await;
    let answer = room.hub.store.messages_after(&main, 0, 100).unwrap();
    let answer = answer.iter().find(|e| e.kind == "agent" && e.data["final"] == true).unwrap();
    let reply = room.send("@a about that", Some(&answer.id)).await;
    assert_eq!(reply.data["replyTo"], json!({"id": answer.id, "author": "a", "text": "reply: group"}));
    room.settle().await;
    let prompts = |id: &str| std::fs::read_to_string(room.dir.join(id).join("prompts.jsonl")).unwrap();
    let replying = Element::new(Tag::ReplyingTo).data("This replies to your message:").data("reply: group");
    assert!(
        prompts("a").contains(&room_line("user", &format!("{replying}\n@a about that"))),
        "the room line carries the quote: {}",
        prompts("a")
    );
    let send = |b: Value| crate::api::dispatch(&room.hub, &Caller::Local, "send", b);
    assert!(send(json!({"botId": "a", "text": "x", "replyTo": answer.id})).await.is_err(), "another chat's message");

    // Sending read the chat; only the answer to the reply is new.
    let unread = || room.hub.bot_value_for_test(&room.group)["unread"].as_i64().unwrap();
    assert_eq!(unread(), 1);
    crate::api::dispatch(&room.hub, &Caller::Local, "markRead", json!({"botId": room.group})).await.unwrap();
    assert_eq!(unread(), 0);

    // Reactions toggle, and reacting to a read message doesn't make it unread.
    let react = |emoji: &str| {
        crate::api::dispatch(&room.hub, &Caller::Local, "react", json!({"entryId": answer.id, "emoji": emoji}))
    };
    react("👍").await.unwrap();
    let reacted = react("✅").await.unwrap();
    assert_eq!(reacted["entry"]["data"]["reactions"], json!(["👍", "✅"]));
    assert_eq!(unread(), 0);
    let undone = react("👍").await.unwrap();
    assert_eq!(undone["entry"]["data"]["reactions"], json!(["✅"]));
    assert!(react("hi").await.is_err(), "only emoji");

    // In a bot's own chat the agent reads the quote before the text.
    let dm = send(json!({"botId": "b", "text": "main"})).await.unwrap();
    room.settle().await;
    send(json!({"botId": "b", "text": "aside", "replyTo": dm["entry"]["id"]})).await.unwrap();
    room.settle().await;
    assert!(
        prompts("b").lines().last().unwrap().contains(&logged(&format!(
            "{}\n\naside",
            Element::new(Tag::ReplyingTo).data("This replies to the user's earlier message:").data("main")
        ))),
        "{}",
        prompts("b")
    );
    room.shutdown().await;
}

#[tokio::test]
async fn stop_ends_the_room_turn_before_the_next_speaker() {
    let room = Room::new();
    room.send("BLOCK everyone look", None).await;
    room.until(|| room.hub.runtime(&room.thread("a")).status == BotStatus::Working, "a starts").await;
    crate::api::dispatch(&room.hub, &Caller::Local, "stop", json!({"botId": room.group})).await.unwrap();
    room.settle().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!room.asked("b"), "b never got a turn after Stop");
    assert!(room.replies(&Lane::main(&room.group)).iter().all(|(_, t)| t != "reply: group"));
    room.shutdown().await;
}

/// `a` answers the room from its group chat there: its own chat's turn doesn't hold the room up.
#[tokio::test]
async fn a_member_busy_in_its_own_chat_answers_the_room_at_once() {
    let room = Room::new();
    let main = Lane::main(&room.group);
    // The room's prompt quotes the chat clipped, so the word that holds the turn lies past the clip.
    let hold = json!({"botId": "a", "text": format!("{} BLOCK", "long work ".repeat(40))});
    crate::api::dispatch(&room.hub, &Caller::Local, "send", hold).await.unwrap();
    room.until(|| room.hub.runtime("a").status == BotStatus::Working, "a starts its own turn").await;
    room.send("@a are you there", None).await;
    room.until(|| !room.replies(&main).is_empty(), "a answers the room while its own turn runs").await;
    assert_eq!(room.replies(&main), [("a".to_owned(), "reply: group".to_owned())]);
    assert_eq!(room.hub.runtime("a").status, BotStatus::Working, "its own turn still runs");
    let notices = room.hub.store.history(&room.group, i64::MAX, 100).unwrap();
    assert!(notices.iter().all(|e| e.kind != "notice"), "nothing says it is busy");
    // Its group chat isn't the box's: it takes no seat under maxThreads and the dispatcher leaves it alone.
    let thread = room.thread("a");
    assert!(room.hub.store.bot(&thread).unwrap().is_some_and(|r| r.config.is_group_chat()));
    assert!(crate::chat::work::of(&room.hub.store, "a").is_empty());
    std::fs::write(room.dir.join("a/release"), "").unwrap();
    room.settle().await;
    room.shutdown().await;
}

/// A room turn that runs long doesn't hold up the member's own chat, and Stop there leaves the room alone; the
/// group's Stop ends it.
#[tokio::test]
async fn the_room_and_a_members_own_chat_never_wait_on_each_other() {
    let room = Room::new();
    let main = Lane::main(&room.group);
    room.send("@a BLOCK hold the room", None).await;
    let thread = room.thread("a");
    room.until(|| room.hub.runtime(&thread).status == BotStatus::Working, "a answers the room").await;
    let send = |text: &str| {
        crate::api::dispatch(&room.hub, &Caller::Local, "send", json!({"botId": "a", "text": text.to_owned()}))
    };
    send("hello").await.unwrap();
    let own = || room.replies(&Lane::main("a"));
    room.until(|| !own().is_empty(), "a's own chat answers meanwhile").await;
    crate::api::dispatch(&room.hub, &Caller::Local, "stop", json!({"botId": "a"})).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(room.hub.runtime(&thread).status, BotStatus::Working, "Stop in its own chat leaves the room turn");
    crate::api::dispatch(&room.hub, &Caller::Local, "stop", json!({"botId": room.group})).await.unwrap();
    room.until(|| room.hub.runtime(&thread).status != BotStatus::Working, "the group's Stop ends it").await;
    assert_eq!(room.replies(&main), [] as [(String, String); 0]);
    room.shutdown().await;
}

/// One group chat per member and group, whose session goes on across room turns until it took `MAX_TURNS`; it goes
/// when the member leaves, and a new one answers when it comes back.
#[tokio::test]
async fn a_group_chat_keeps_its_session_and_goes_with_the_member() {
    let room = Room::new();
    let ask = async |text: &str| {
        room.send(text, None).await;
        room.settle().await;
        let prompts = std::fs::read_to_string(room.dir.join("a/prompts.jsonl")).unwrap();
        prompts.lines().last().unwrap().to_owned()
    };
    // The sessions `a`'s agent began (the fixture names every session alike); its own chat stays quiet here.
    let begun = || {
        let log = std::fs::read_to_string(room.dir.join("a/sessions.jsonl")).unwrap_or_default();
        log.lines().filter(|l| l.contains("\"session/new\"")).count()
    };
    let thread = room.thread("a");
    let row = || room.hub.store.bot(&thread).unwrap().filter(|r| !r.deleted);
    ask("@a first").await;
    assert_eq!(begun(), 1);
    let prompt = ask("@a second").await;
    assert_eq!(begun(), 1, "the same session");
    assert!(
        prompt.contains(&room_line("user", "@a second")) && !prompt.contains("@a first"),
        "only what's new: {prompt}"
    );
    // What the user said in the room reaches the member's dreaming as the user's words.
    let read = room.hub.store.conversation_since("a", std::slice::from_ref(&room.group), 0, 100).unwrap();
    assert!(read.iter().any(|e| e.data["text"] == "@a second"));

    // A session that took its room turns starts over, and reads the room's recent lines again.
    room.hub.store.kv_set(&chats::turns_key(&thread), &chats::MAX_TURNS.to_string()).unwrap();
    let prompt = ask("@a third").await;
    assert_eq!(begun(), 2, "a new session");
    assert!(prompt.contains("@a first"), "a new session reads the room: {prompt}");

    room.hub.update_bot(&json!({"id": room.group, "members": ["b"]})).unwrap();
    assert!(row().is_none(), "it left with the member");
    // Back in the group, the member answers from a new group chat, which keeps its session in turn.
    room.hub.update_bot(&json!({"id": room.group, "members": ["a", "b"]})).unwrap();
    ask("@a fourth").await;
    assert_eq!(begun(), 3, "a new thread, a new session");
    let prompt = ask("@a fifth").await;
    assert_eq!(begun(), 3, "the new thread keeps its session");
    assert!(!prompt.contains("@a fourth"), "only what's new: {prompt}");
    assert!(row().is_some_and(|r| r.config.is_group_chat() && r.session_id.is_some()));

    // The group's deletion takes its group chats with it.
    room.hub.delete_bot(&room.group).unwrap();
    assert!(row().is_none() && room.hub.store.kv_get(&chats::turns_key(&thread)).is_none());
    room.shutdown().await;
}

/// A card in a group waits on the group chat of the member that raised it; a thread's on that thread.
#[test]
fn a_card_in_a_group_is_answered_by_its_members_group_chat() {
    let card = |author: &str, thread: Option<&str>| Entry {
        bot_id: "g".into(),
        kind: "permission".into(),
        data: json!({"author": author, "thread": thread.map(|id| json!({"id": id}))}),
        ..said("")
    };
    assert_eq!(crate::chat::work::card_actor(&card("a", None)), chats::id("g", "a"));
    assert_eq!(crate::chat::work::card_actor(&card("g", None)), "g", "the chat's own");
    assert_eq!(crate::chat::work::card_actor(&card("a", Some("thread-1"))), "thread-1");
}

/// The room stopped waiting for a member that ran long: its answer still asks who it names.
#[tokio::test]
async fn a_member_that_outlives_the_room_still_has_its_mentions_asked() {
    let room = Room::new();
    let main = Lane::main(&room.group);
    // The fixture answers in two chunks 0.4 s apart, so a 200 ms wait always ends first.
    room.hub.groups.set_member_timeout(Duration::from_millis(200));
    room.send("@a PING take your time", None).await;
    room.until(|| room.asked("b"), "b is asked after the overdue answer").await;
    let prompts = std::fs::read_to_string(room.dir.join("b/prompts.jsonl")).unwrap();
    assert!(prompts.contains(&room_line("a", "@b over to you")), "b sees what named it: {prompts}");
    assert_eq!(room.replies(&main), [("a".to_owned(), "@b over to you".to_owned())]);
    room.shutdown().await;
}

#[tokio::test]
async fn a_timed_out_member_is_not_asked_twice_by_a_later_mention() {
    let room = Room::new();
    let lane = Lane::main(&room.group);
    room.hub.add_entry(&lane, EntryKind::User, 1, &json!({"text": "BLOCK"}));
    let citation = room
        .hub
        .add_entry(&lane, EntryKind::Agent, 1, &json!({"author": "a", "text": "@b check", "final": true}))
        .unwrap();
    let cited_seq = citation.seq;
    let (mut turn, _) = room.hub.groups.start(&lane);
    turn.late = Some(cited_seq);
    room.hub.groups.set_member_timeout(Duration::from_millis(30));
    let mut asked = HashMap::new();
    run(&room.hub, &room.group, &lane, &turn, &mut asked).await.unwrap();
    assert_eq!(asked.get("b").copied(), Some(cited_seq));
    room.until(|| room.asked("b"), "b is asked once").await;
    // Re-running with the same mention must not re-send `Cmd::Group` to the timed-out member.
    run(&room.hub, &room.group, &lane, &turn, &mut asked).await.unwrap();
    stop(&room.hub, &room.group);
    room.settle().await;
    assert_eq!(room.hub.store.kv_get(&chats::turns_key(&room.thread("b"))).as_deref(), Some("1"));
    let prompts = std::fs::read_to_string(room.dir.join("b/prompts.jsonl")).unwrap();
    assert_eq!(prompts.lines().count(), 1, "the timed-out b is not re-entered: {prompts}");
    room.shutdown().await;
}

#[tokio::test]
async fn losing_member_dispatch_keeps_the_existing_flight() {
    let room = Room::new();
    let lane = Lane::main(&room.group);
    let (turn, _) = room.hub.groups.start(&lane);
    let cfg = group(&room.hub, &room.group).unwrap();
    let roster = members(&room.hub, &cfg);
    let member = roster[0].clone();
    let ctx = Arc::new(DispatchContext {
        hub: room.hub.clone(),
        group: cfg,
        members: roster,
        lane,
        epoch: turn.epoch,
        member_gen: 0,
        since: turn.since,
        entry_id: turn.entry_id.clone(),
        after_seq: turn.after_seq,
        round: 0,
        replies: 0,
        since_user: vec![],
    });
    assert!(room.hub.groups.begin_member(&room.group, turn.epoch, &member.id));
    let outcome =
        dispatch_member(ctx, member.clone(), Arc::new(Semaphore::new(1)), Arc::new(DispatchGate::default())).await;
    assert_eq!(outcome.shown, 0);
    assert_eq!(room.hub.groups.inflight_len(&room.group), 1);
    assert!(!room.hub.groups.begin_member(&room.group, turn.epoch, &member.id));
    assert!(!room.asked(&member.id));
    room.hub.groups.end_member(&room.group, turn.epoch, &member.id);
    assert_eq!(room.hub.groups.inflight_len(&room.group), 0);
    room.shutdown().await;
}

#[test]
fn pass_is_recognized_loosely() {
    for t in [
        "(pass)",
        " (pass) ",
        "\"(pass)\"",
        "[PASS]",
        "[pass]",
        "  [PASS]  ",
        "\n\n[PASS]\n",
        "[PASS].",
        "[PASS]。",
        "**[PASS]**",
        "**(pass)**",
        "pass",
        "PASS",
        "pass.",
        "",
        "   ",
    ] {
        assert!(is_pass(t), "{t:?}");
    }
    for t in [
        "I'll pass this to Bob",
        "Done. Result: [PASS]",
        "Use (pass) when silent.",
        "The test got [PASS] on CI",
        "- [PASS]",
        "...",
        "***",
        "pass?",
    ] {
        assert!(!is_pass(t), "{t:?}");
    }
}

#[test]
fn a_shown_reply_loses_its_parting_pass() {
    for (t, want) in [
        (
            "Added heavy cream to **Need to buy**. Anything else? (pass)",
            "Added heavy cream to **Need to buy**. Anything else?",
        ),
        (
            "Added heavy cream to **Need to buy**. Anything else? [PASS]",
            "Added heavy cream to **Need to buy**. Anything else?",
        ),
        ("Saved, so you won't have to tell me again. (pass)", "Saved, so you won't have to tell me again."),
        ("**Nothing new in the inbox.**\n\n(pass)", "**Nothing new in the inbox.**"),
        ("**Nothing new in the inbox.**\n\n[PASS]", "**Nothing new in the inbox.**"),
        ("Shipped.\n[PASS]", "Shipped."),
        ("已处理。\n(pass)", "已处理。"),
        ("Shipped.\n(pass).", "Shipped."),
        ("Shipped.\n[pass].", "Shipped."),
        ("Done. **(PASS)**", "Done."),
        ("Done. **[PASS]**", "Done."),
        ("沒有新郵件。(pass)。", "沒有新郵件。"),
        ("沒有新郵件。[PASS]。", "沒有新郵件。"),
    ] {
        assert_eq!(without_parting_pass(t).as_deref(), Some(want), "{t:?}");
    }
    // A reply's own closing marks stay; only those wrapping the token go.
    for (t, want) in [
        ("**Nothing new in the inbox.** (pass)", "**Nothing new in the inbox.**"),
        ("*Done.* [PASS]", "*Done.*"),
        ("**Done. (pass)**", "**Done.**"),
        ("*Done. [PASS]*", "*Done.*"),
        ("**Done.**(pass)", "**Done.**"),
        ("He said \"ok.\" (pass)", "He said \"ok.\""),
        ("He said \"ok. [PASS]\"", "He said \"ok.\""),
    ] {
        assert_eq!(without_parting_pass(t).as_deref(), Some(want), "{t:?}");
    }
    for t in [
        "(pass)",
        "[PASS]",
        "\n\n[PASS]\n",
        "",
        "Done. Result: [PASS]",
        "Use (pass) when silent.",
        "The test got [PASS] on CI",
        "Test 1: OK\n[PASS]",
        "Result:\n[PASS]",
        "- lint: ok\n[PASS]",
        "Nightly checks:\n- build (fail)\n- lint (pass)",
        "Nightly checks:\n- build [FAIL]\n- lint [PASS]",
        "I'll pass this to Bob",
        "條件(pass)",
        "條件[PASS]",
    ] {
        assert_eq!(without_parting_pass(t), None, "{t:?}");
    }
}

#[test]
fn a_routine_that_ends_in_a_pass_says_nothing() {
    for t in [
        "(pass)",
        "[PASS]",
        "[pass]",
        "  [PASS]  ",
        "\n\n[PASS]\n",
        "Product newsletter, doesn't qualify. (pass)",
        "Product newsletter, doesn't qualify. [PASS]",
        "**Nothing new in the inbox.**\n\n(pass)",
        "**Nothing new in the inbox.**\n\n[PASS]",
        "All quiet.\n  (pass)  \n",
        "All quiet.\n  [pass]  \n",
        "Shipped.\n[PASS]",
        "已处理。\n(pass)",
        "Shipped.\n(pass).",
        "Shipped.\n[PASS].",
        "**(pass)**",
        "**[PASS]**",
        "產品電子報，不符合條件。(pass)",
        "沒有新郵件。(pass)。",
        "沒有新郵件。[PASS]。",
        "",
    ] {
        assert!(ends_in_pass(t), "{t:?}");
    }
    for t in [
        "I'll pass this to Bob",
        "Nothing to pass.",
        "All tests pass.",
        "Something to report.",
        "Build failed.\n***",
        "The (pass) line was empty.\nso nothing ran",
        "Done. Result: [PASS]",
        "Use (pass) when silent.",
        "The test got [PASS] on CI",
        "Test 1: OK\n[PASS]",
        "Result:\n[PASS]",
        "- lint: ok\n[PASS]",
        "Nightly checks:\n- build (fail)\n- lint (pass)",
        "Nightly checks:\n- build [FAIL]\n- lint [PASS]",
        "- (pass)",
        "- [PASS]",
        "條件(pass)",
        "條件[PASS]",
    ] {
        assert!(!ends_in_pass(t), "{t:?}");
    }
}

#[test]
fn remote_members_match_full_address_and_bare_agent_without_cross_host_confusion() {
    let remote = |id: &str, name: &str| -> GroupMember {
        let address = id.parse::<codync_network::Address>().unwrap();
        GroupMember {
            id: id.to_owned(),
            name: name.to_owned(),
            description: String::new(),
            skills: Vec::new(),
            lead: false,
            kind: MemberKind::Remote { address, target: None },
        }
    };
    let members = [GroupMember::local(bot("owner", "Owner")), remote("coder@laptop", "Coder")];
    let ids = |text: &str| -> Vec<String> {
        responders(&members, &[said(text)], ReplyPolicy::Auto, "").into_iter().map(|m| m.id.clone()).collect()
    };
    assert_eq!(ids("@coder@laptop check workspace"), ["coder@laptop"]);
    assert_eq!(ids("@coder check workspace"), ["coder@laptop"]);
    // Qualified mention for a different computer does not match; do not default to the room owner.
    assert_eq!(ids("@coder@other hi"), Vec::<String>::new());
}

#[test]
fn valid_members_allows_remote_addresses_and_rejects_cloud_and_groups() {
    let dir = std::env::temp_dir().join(format!("codync-group-valid-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("test.db")).unwrap();
    store.save_bot(&bot("local", "Local")).unwrap();
    let mut grp: BotConfig =
        serde_json::from_value(json!({"id": "other-group", "kind": "group", "name": "Other", "members": ["local"]}))
            .unwrap();
    grp.members = vec!["local".into()];
    store.save_bot(&grp).unwrap();

    let kept = valid_members(
        &store,
        "new-group",
        &[
            "local".into(),
            "reviewer@desk".into(),
            "Reviewer@Desk".into(),
            "tester@server.work".into(),
            // Bare `@cloud` parses as Address but is not a remote member (`is_remote_address`).
            "assistant@cloud".into(),
            "assistant@cloud.work".into(),
            "missing-local".into(),
        ],
    )
    .unwrap();
    assert_eq!(kept, ["local", "reviewer@desk", "tester@server.work", "assistant@cloud.work"]);

    let err = valid_members(&store, "new-group", &["other-group".into()]).unwrap_err().to_string();
    assert!(err.contains("group can't be a member"), "{err}");
    let err = valid_members(&store, "new-group", &["missing-local".into()]).unwrap_err().to_string();
    assert!(err.contains("at least one bot"), "{err}");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn remote_mentions_disambiguate_same_name_across_computers() {
    let remote = |id: &str, name: &str| -> GroupMember {
        let address = id.parse::<codync_network::Address>().unwrap();
        GroupMember {
            id: id.to_owned(),
            name: name.to_owned(),
            description: String::new(),
            skills: Vec::new(),
            lead: false,
            kind: MemberKind::Remote { address, target: None },
        }
    };
    let members = [
        GroupMember::local(bot("a", "Alice")),
        remote("chief@oracle-sj-node", "Chief"),
        remote("chief@macbook-pro", "Chief"),
        remote("tester@server.work", "QA Bot"),
    ];
    let ids = |text: &str| -> Vec<String> {
        responders(&members, &[said(text)], ReplyPolicy::Auto, "").into_iter().map(|b| b.id.clone()).collect()
    };
    assert_eq!(ids("@chief@oracle-sj-node please check"), ["chief@oracle-sj-node"]);
    assert_eq!(ids("@Chief@macbook-pro over to you"), ["chief@macbook-pro"]);
    assert_eq!(ids("@chief please check"), ["chief@oracle-sj-node", "chief@macbook-pro"]);
    // Partial `@agent@computer` is explicit but unmatched; it never degrades to the default responder.
    assert_eq!(ids("@tester@server check"), Vec::<String>::new());
    assert_eq!(ids("@tester@server.work check"), ["tester@server.work"]);
    assert_eq!(ids("@qa check"), ["tester@server.work"]);
}

#[tokio::test]
async fn message_group_wakes_targeted_member_without_leaking_private_chat() {
    let room = Room::with(&["a", "b"]);
    let main = Lane::main(&room.group);

    // Seed private 1-on-1 history on `a` so we can verify none of it leaks into the group.
    crate::api::dispatch(&room.hub, &Caller::Local, "send", json!({"botId": "a", "text": "PRIVATE_DM_SECRET_123"}))
        .await
        .unwrap();
    room.settle().await;

    let res = crate::chat::team::call_async(
        &room.hub,
        "a",
        "a",
        "message_group",
        &json!({
            "groupId": &room.group,
            "message": "TRIGGER_REPLY please inspect",
            "mentions": ["b"]
        }),
    )
    .await
    .unwrap();
    assert_eq!(res["author"], "a");
    assert_eq!(res["mentions"], json!(["b"]));

    room.until(|| room.replies(&main).len() == 2, "b replies to message_group").await;
    room.settle().await;

    assert_eq!(
        room.replies(&main),
        [("a".to_owned(), "TRIGGER_REPLY please inspect".to_owned()), ("b".to_owned(), "reply: group".to_owned()),]
    );

    // Sender `a`'s group reply thread was NOT woken by its own message_group post.
    let a_prompts = std::fs::read_to_string(room.dir.join("a/prompts.jsonl")).unwrap();
    assert!(!a_prompts.contains("<group_chat"), "sender should not reply to itself: {a_prompts}");

    // Target `b` saw `from="a"` (not `user`) and never saw `a`'s private DM.
    let b_prompts = std::fs::read_to_string(room.dir.join("b/prompts.jsonl")).unwrap();
    assert!(b_prompts.contains(&room_line("a", "TRIGGER_REPLY please inspect")), "{b_prompts}");
    assert!(!b_prompts.contains(&room_line("user", "TRIGGER_REPLY please inspect")), "{b_prompts}");
    assert!(!b_prompts.contains("PRIVATE_DM_SECRET_123"), "{b_prompts}");

    room.shutdown().await;
}

#[tokio::test]
async fn group_project_workspace_validation_binding_isolation_and_reconfigure() {
    async fn settle_threads(hub: &Hub, threads: &[String]) {
        tokio::time::timeout(WAIT, async {
            loop {
                tokio::time::sleep(Duration::from_millis(150)).await;
                let idle = ["a", "b"]
                    .into_iter()
                    .map(str::to_owned)
                    .chain(threads.iter().cloned())
                    .all(|id| hub.runtime(&id).status == BotStatus::Idle);
                if idle && hub.bots_json(0).unwrap().iter().all(|b| b["status"] == "idle") {
                    break;
                }
            }
        })
        .await
        .expect("threads settle");
    }

    let room = Room::new();
    let ws1 = room.dir.join("ws1");
    let ws2 = room.dir.join("ws2");
    std::fs::create_dir_all(ws1.join(".git")).unwrap();
    std::fs::write(ws1.join(".git/HEAD"), "ref: refs/heads/feat/shared-ws\n").unwrap();
    std::fs::create_dir_all(&ws2).unwrap();

    // Validation on create_bot & update_bot: >1 project, nonexistent, relative, and dangerous system dirs fail.
    let make = |projects: Value| {
        let mut cfg: BotConfig = serde_json::from_value(
            json!({"id": "", "kind": "group", "name": "WS", "members": ["a", "b"], "projects": projects}),
        )
        .unwrap();
        cfg.cwd.clear();
        room.hub.create_bot(cfg)
    };
    assert!(make(json!([ws1, ws2])).is_err(), "group rejects more than one workspace");
    assert!(make(json!([room.dir.join("missing")])).is_err(), "group rejects nonexistent path");
    assert!(make(json!(["relative/path"])).is_err(), "group rejects relative path");
    if std::path::Path::new("/etc").is_dir() {
        assert!(make(json!(["/etc"])).is_err(), "group rejects system directory /etc");
    }
    if std::path::Path::new("/").is_dir() {
        assert!(make(json!(["/"])).is_err(), "group rejects root /");
    }

    // Creating a group with a bound project workspace creates a distinct group from the unbound `room.group`.
    let bound = make(json!([ws1])).unwrap();
    let bound_id = bound["id"].as_str().unwrap().to_owned();
    assert_ne!(bound_id, room.group, "bound group does not collapse onto unbound group with same members");
    assert_eq!(bound["cwd"], "");
    assert_eq!(bound["projects"], json!([ws1]));
    assert_eq!(bound["gitRepo"], true);
    assert_eq!(bound["projectGitRepos"], json!([true]));

    // Sending to the bound group runs member `a` in `ws1` and injects workspace + git + remote metadata.
    let send_to = |bot_id: &str, text: &str| {
        crate::api::dispatch(&room.hub, &Caller::Local, "send", json!({"botId": bot_id, "text": text}))
    };

    let t_bound_a = chats::id(&bound_id, "a");
    let t_unbound_a = room.thread("a");
    send_to(&bound_id, "@a hello workspace").await.unwrap();
    settle_threads(&room.hub, &[t_bound_a.clone(), t_unbound_a.clone()]).await;

    let bound_cfg = room.hub.store.bot(&t_bound_a).unwrap().unwrap().config;
    assert_eq!(bound_cfg.cwd, ws1.to_string_lossy());
    assert_eq!(bound_cfg.projects, Vec::<String>::new());

    let ws1_sessions = std::fs::read_to_string(ws1.join("sessions.jsonl")).unwrap();
    let ws1_session_req: Value = serde_json::from_str(ws1_sessions.lines().last().unwrap()).unwrap();
    assert_eq!(ws1_session_req["params"]["cwd"], json!(ws1));

    let ws1_prompt: String =
        serde_json::from_str(std::fs::read_to_string(ws1.join("prompts.jsonl")).unwrap().lines().last().unwrap())
            .unwrap();
    assert!(ws1_prompt.contains(&format!("Shared group project workspace: {}", ws1.display())), "{ws1_prompt}");
    assert!(ws1_prompt.contains("(on computer \""), "{ws1_prompt}");
    assert!(
        ws1_prompt.contains(&format!("Git repository: {} (branch: feat/shared-ws)", ws1.display())),
        "{ws1_prompt}"
    );
    assert!(ws1_prompt.contains("remote peer"), "{ws1_prompt}");

    // Strict isolation: member `a`'s 1-on-1 DM and the unbound group still execute in `dir/a`.
    send_to("a", "dm check").await.unwrap();
    send_to(&room.group, "@a unbound check").await.unwrap();
    settle_threads(&room.hub, &[t_bound_a.clone(), t_unbound_a.clone()]).await;

    let own_a = room.dir.join("a");
    assert_eq!(room.hub.store.bot(&t_unbound_a).unwrap().unwrap().config.cwd, own_a.to_string_lossy());
    let own_sessions = std::fs::read_to_string(own_a.join("sessions.jsonl")).unwrap();
    for line in own_sessions.lines() {
        let v: Value = serde_json::from_str(line).unwrap();
        assert_eq!(v["params"]["cwd"], json!(own_a));
    }

    // Editing member `a`'s setup (`follow`) keeps the bound group thread on `ws1`.
    room.hub.update_bot(&json!({"id": "a", "description": "updated member"})).unwrap();
    assert_eq!(room.hub.store.bot(&t_bound_a).unwrap().unwrap().config.cwd, ws1.to_string_lossy());

    // An older client omitting `projects` on group `update_bot` preserves the bound workspace and thread cwd.
    room.hub.update_bot(&json!({"id": bound_id, "name": "Crew Renamed", "description": "Keep ws1"})).unwrap();
    let kept = room.hub.store.bot(&bound_id).unwrap().unwrap().config;
    assert_eq!(kept.projects, vec![ws1.to_string_lossy().into_owned()]);
    assert_eq!(room.hub.store.bot(&t_bound_a).unwrap().unwrap().config.cwd, ws1.to_string_lossy());

    // Updating the bound group's workspace to `ws2` rejects dangerous folders first, then reconfigures `t_bound_a`.
    if std::path::Path::new("/etc").is_dir() {
        assert!(room.hub.update_bot(&json!({"id": bound_id, "projects": ["/etc"]})).is_err());
    }
    room.hub.update_bot(&json!({"id": bound_id, "projects": [ws2]})).unwrap();
    assert_eq!(room.hub.store.bot(&t_bound_a).unwrap().unwrap().config.cwd, ws2.to_string_lossy());
    send_to(&bound_id, "@a now in ws2").await.unwrap();
    settle_threads(&room.hub, &[t_bound_a.clone(), t_unbound_a.clone()]).await;

    let ws2_sessions = std::fs::read_to_string(ws2.join("sessions.jsonl")).unwrap();
    let ws2_session_req: Value = serde_json::from_str(ws2_sessions.lines().last().unwrap()).unwrap();
    assert_eq!(ws2_session_req["method"], "session/new");
    assert_eq!(ws2_session_req["params"]["cwd"], json!(ws2));
    let ws2_prompt: String =
        serde_json::from_str(std::fs::read_to_string(ws2.join("prompts.jsonl")).unwrap().lines().last().unwrap())
            .unwrap();
    assert!(ws2_prompt.contains("@a hello workspace"), "fresh session replays recent room lines: {ws2_prompt}");
    assert!(ws2_prompt.contains(&format!("Shared group project workspace: {}", ws2.display())), "{ws2_prompt}");
    assert!(!ws2_prompt.contains("Git repository:"), "ws2 is not a git repo: {ws2_prompt}");

    // Clearing the bound group's workspace falls back to `member.cwd` (`dir/a`) and starts a fresh session.
    room.hub.update_bot(&json!({"id": bound_id, "projects": []})).unwrap();
    assert_eq!(room.hub.store.bot(&t_bound_a).unwrap().unwrap().config.cwd, own_a.to_string_lossy());
    let before_cleared = std::fs::read_to_string(own_a.join("prompts.jsonl")).unwrap_or_default().lines().count();
    send_to(&bound_id, "@a fallback check").await.unwrap();
    settle_threads(&room.hub, &[t_bound_a, t_unbound_a]).await;
    let own_prompts = std::fs::read_to_string(own_a.join("prompts.jsonl")).unwrap();
    assert_eq!(own_prompts.lines().count(), before_cleared + 1);
    let last_prompt: String = serde_json::from_str(own_prompts.lines().last().unwrap()).unwrap();
    assert!(!last_prompt.contains("Shared group project workspace:"), "{last_prompt}");
    assert!(
        last_prompt.contains("@a now in ws2"),
        "fresh session after clear replays recent room lines: {last_prompt}"
    );

    room.shutdown().await;
}

#[tokio::test]
async fn group_queues_user_message_while_room_running_and_drains_after_turn() {
    let room = Room::new();
    let main = Lane::main(&room.group);
    let group_cfg = room.hub.store.bot(&room.group).unwrap().unwrap().config;

    let first = room.send("@a BLOCK first", None).await;
    assert_eq!(first.data["status"], "sent");
    room.until(|| room.hub.runtime(&room.thread("a")).status == BotStatus::Working, "a starts first turn").await;
    assert_eq!(room.hub.group_runtime(&group_cfg).status, BotStatus::Working);

    let second = room.send("@b second", None).await;
    assert_eq!(second.data["status"], "queued", "message sent while room running must queue");

    // Between member turns (or even if no member thread were busy), group_runtime stays Working while running.
    assert!(room.hub.groups.is_running(&room.group));
    assert_eq!(room.hub.group_runtime(&group_cfg).status, BotStatus::Working);

    // Release `a` so first turn finishes, and allow `b` not to block on the historical `BLOCK` line when `second` drains.
    std::fs::write(room.dir.join("a/release"), "go").unwrap();
    std::fs::write(room.dir.join("b/release"), "go").unwrap();
    room.until(|| room.replies(&main).len() == 2, "a replies then queued b turn drains and replies").await;
    room.settle().await;

    let updated_second = room.hub.store.entry(&second.id).unwrap();
    assert_eq!(updated_second.data["status"], "sent");
    assert_eq!(
        room.replies(&main),
        [("a".to_owned(), "reply: group".to_owned()), ("b".to_owned(), "reply: group".to_owned())]
    );
    assert_eq!(room.hub.group_runtime(&group_cfg).status, BotStatus::Idle);
    room.shutdown().await;
}

#[tokio::test]
async fn group_steer_targets_admin_or_fallback_without_cancelling_non_admin_members() {
    let room = Room::new();
    let main = Lane::main(&room.group);

    let first = room.send("@a BLOCK hold", None).await;
    assert_eq!(first.data["status"], "sent");
    room.until(|| room.hub.runtime(&room.thread("a")).status == BotStatus::Working, "a is blocked in turn 1").await;

    // Allow `b` to answer the steered message without blocking on the historical `BLOCK` line.
    std::fs::write(room.dir.join("b/release"), "go").unwrap();
    let queued = room.send("@b urgent steer", None).await;
    assert_eq!(queued.data["status"], "queued");

    let res =
        crate::api::dispatch(&room.hub, &Caller::Local, "steer", json!({"botId": room.group, "entryId": queued.id}))
            .await
            .unwrap();
    assert_eq!(res, json!({}));

    let steered = room.hub.store.entry(&queued.id).unwrap();
    assert_eq!(steered.data["status"], "sent");

    room.until(|| room.replies(&main).iter().any(|(who, _)| who == "b"), "b answers steered message").await;
    // Rule b: non-target `a` must NOT be cancelled by steering `@b`.
    assert_eq!(room.hub.runtime(&room.thread("a")).status, BotStatus::Working, "a stays running undisturbed");

    std::fs::write(room.dir.join("a/release"), "go").unwrap();
    room.settle().await;

    let replies = room.replies(&main);
    assert_eq!(
        replies,
        [("b".to_owned(), "reply: group".to_owned()), ("a".to_owned(), "reply: group".to_owned())],
        "b answers steer immediately while non-admin a completes undisturbed"
    );
    room.shutdown().await;
}

#[tokio::test]
async fn group_unqueue_marks_cancelled_removed_and_cleans_uploads() {
    use base64::Engine as _;

    let room = Room::new();
    let main = Lane::main(&room.group);
    let group_cfg = room.hub.store.bot(&room.group).unwrap().unwrap().config;

    room.send("@a BLOCK hold", None).await;
    room.until(|| room.hub.runtime(&room.thread("a")).status == BotStatus::Working, "a is running").await;

    let upload_id = uuid::Uuid::new_v4().to_string();
    let payload = base64::engine::general_purpose::STANDARD.encode(b"secret attachment");
    crate::api::dispatch(
        &room.hub,
        &Caller::Local,
        "upload",
        json!({
            "botId": room.group,
            "uploadId": upload_id,
            "name": "note.txt",
            "data": payload,
            "offset": 0,
            "done": true,
        }),
    )
    .await
    .unwrap();
    let upload_dir = crate::chat::uploads::root(&group_cfg).join(upload_id.to_ascii_lowercase());
    assert!(upload_dir.join("note.txt").exists(), "upload must exist on disk before unqueue");

    let queued = crate::api::dispatch(
        &room.hub,
        &Caller::Local,
        "send",
        json!({"botId": room.group, "text": "@b never run this", "attachments": [upload_id]}),
    )
    .await
    .unwrap();
    let queued_id = queued["entry"]["id"].as_str().unwrap().to_owned();
    assert_eq!(queued["entry"]["data"]["status"], "queued");

    let unqueue_res =
        crate::api::dispatch(&room.hub, &Caller::Local, "unqueue", json!({"botId": room.group, "entryId": queued_id}))
            .await
            .unwrap();
    assert_eq!(unqueue_res, json!({}));

    let entry = room.hub.store.entry(&queued_id).unwrap();
    assert_eq!(entry.data["status"], "cancelled");
    assert_eq!(entry.data["removed"], true);
    assert!(!upload_dir.exists(), "attachment directory must be deleted from disk on unqueue");

    for method in ["unqueue", "steer"] {
        let err =
            crate::api::dispatch(&room.hub, &Caller::Local, method, json!({"botId": room.group, "entryId": queued_id}))
                .await
                .unwrap_err()
                .to_string();
        assert!(err.contains("that message isn't waiting any more"), "{method}: {err}");
    }

    std::fs::write(room.dir.join("a/release"), "go").unwrap();
    room.until(|| room.replies(&main).len() == 1, "a finishes its turn").await;
    room.settle().await;
    assert!(!room.asked("b"), "unqueued message must not run after turn ends");
    room.shutdown().await;
}

#[test]
fn a_bot_lists_only_its_own_group_chats_that_work() {
    let dir = std::env::temp_dir().join(format!("codync-replies-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("test.db")).unwrap();
    let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
    let hub = Hub::new(store, "test-host".into(), identity, "test-token".into(), 0);
    let at = |group: &str, member: &str, status: BotStatus, started: i64| {
        hub.set_runtime(&chats::id(group, member), |rt| {
            rt.status = status;
            rt.started_at = Some(started);
            rt.activity = "Reading".into();
        });
    };
    at("g2", "a", BotStatus::Working, 2);
    at("g1", "a", BotStatus::NeedsYou, 1);
    at("g3", "a", BotStatus::Idle, 3);
    at("g4", "ba", BotStatus::Working, 4);
    let rows = chats::working(&hub, "a");
    assert_eq!(
        rows,
        json!([
            {"group": "g1", "status": "needsYou", "activity": "Reading", "startedAt": 1},
            {"group": "g2", "status": "working", "activity": "Reading", "startedAt": 2},
        ]),
        "a's live ones, oldest first; not its idle one, nor another member's whose id ends the same"
    );
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn a_bot_goes_out_without_a_group_chat_that_is_removed_mid_turn() {
    let dir = std::env::temp_dir().join(format!("codync-replies-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("test.db")).unwrap();
    let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
    let hub = Hub::new(store, "test-host".into(), identity, "test-token".into(), 0);
    let member = bot("a", "Alice");
    hub.store.save_bot(&member).unwrap();
    let id = chats::id("g", "a");
    let room = crate::chat::work::as_side(&member, member.clone(), id.clone(), 0);
    hub.store.save_bot(&room).unwrap();
    hub.set_runtime(&id, |rt| rt.status = BotStatus::Working);
    let mut events = hub.events.subscribe();
    chats::forget(&hub, "g", "a");
    let mut last = None;
    while let Ok(event) = events.try_recv() {
        if event["type"] == "bot" && event["bot"]["id"] == "a" {
            last = Some(event);
        }
    }
    let last = last.expect("the member went out");
    assert_eq!(last["bot"]["groupChats"], json!([]), "its removed group chat is gone from it");
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_starts_its_own_task_from_its_group_chat_and_the_room_hears_it_start() {
    let dir = std::env::temp_dir().join(format!("codync-room-work-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("test.db")).unwrap();
    let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
    let hub = Hub::new(store, "test-host".into(), identity, "test-token".into(), 0);
    // The member's task works in its own folder: one that exists on every system (`/tmp` is no full path on Windows).
    // Occupy the single seat so both added tasks remain Waiting under Fork's Governor.
    let member = BotConfig { cwd: dir.to_string_lossy().into_owned(), max_threads: Some(1), ..bot("a", "Alice") };
    hub.store.save_bot(&member).unwrap();
    crate::chat::work::put_working_for_test(&hub.store, "a", "thread-busy");
    let _busy_rx = hub.attach_bot_for_test("thread-busy");
    // Private and group work have separate ceilings; occupy the group seat explicitly so this test still exercises
    // queued group work rather than relying on the private task to block it.
    let mut tasks: Vec<Value> = serde_json::from_str(&hub.store.kv_get("work.a").unwrap()).unwrap();
    tasks.push(json!({
        "id": "group-busy", "title": "Group work", "brief": "x", "status": "working", "order": 0,
        "createdAt": 0, "thread": "group-thread", "chat": {"group": {"id": "g", "name": "Crew"}}
    }));
    hub.store.kv_set("work.a", &serde_json::to_string(&tasks).unwrap()).unwrap();
    let group: BotConfig = serde_json::from_value(json!({
        "id": "g", "kind": "group", "name": "Crew", "members": ["a"], "cwd": "/tmp"
    }))
    .unwrap();
    hub.store.save_bot(&group).unwrap();
    let id = chats::id("g", "a");
    hub.store.save_bot(&crate::chat::work::as_side(&member, member.clone(), id.clone(), 0)).unwrap();
    let args = json!({"title": "Ship the fix", "brief": "The room decided: patch the login redirect."});
    let add = async |args: Value| crate::chat::work::call(&hub, &id, "add_task", &args).await;
    let refusal = "add_task works only while you answer in this group chat";
    assert_eq!(add(args.clone()).await.unwrap_err().to_string(), refusal, "no room turn runs");

    hub.set_runtime(&id, |rt| {
        rt.status = BotStatus::Working;
        rt.lane = Some(Lane::main("g"));
    });
    let answer = add(args.clone()).await.expect("added");
    let task = answer["taskId"].as_str().unwrap().to_owned();
    assert!(answer["note"].as_str().is_some_and(|n| n.contains("this group chat")), "{answer}");
    // A chat of the bot's: its tasks may follow one another, as in its own chat.
    let after = json!({"title": "Then the docs", "brief": "Document it.", "after": task});
    let then = add(after).await.expect("follows the first");

    // The member's own work, tagged with the group; the box's tools work on it from the group chat too.
    let work = crate::chat::work::wire(&hub, &member);
    let row = work.as_array().unwrap().iter().find(|t| t["id"] == task.as_str()).expect("in the member's box");
    assert_eq!(row["group"], json!({"id": "g", "name": "Crew"}));
    assert!(row["source"].is_null(), "still the bot's own work");
    let status = crate::chat::work::call(&hub, &id, "work_status", &json!({})).await.expect("its box");
    assert!(status["tasks"].as_array().is_some_and(|t| t.len() == 4), "{status}");
    let steer = json!({"task": then["taskId"], "how": "first"});
    crate::chat::work::call(&hub, &id, "steer_task", &steer).await.expect("steered from the group chat");
    crate::chat::work::call(&hub, "a", "steer_task", &json!({"task": task, "how": "first"}))
        .await
        .expect("and from its own chat");

    // The room's line, from the member.
    let lines = hub.store.messages_after(&Lane::main("g"), 0, 10).unwrap();
    let line = lines.first().expect("a line in the group");
    assert_eq!((line.kind.as_str(), line.data["author"].as_str()), ("agent", Some("a")));
    assert_eq!(line.data["text"], "Started: Ship the fix");
    assert_eq!(line.data["groupTask"]["status"], "started");
    assert_eq!(line.data["groupTask"]["task"], task.as_str());
    // The member's own chat is told nothing: its box and memory are the same in both.
    assert!(hub.store.messages_after(&Lane::main("a"), 0, 10).unwrap().is_empty());

    // The line is the host's: it moves no read position of the member's in the room.
    assert_eq!(hub.store.last_spoke(&Lane::main("g"), "a"), 0);

    // Stopped, the room hears no end from the host while a report will speak for it; tried again, that it starts
    // again; dropped while it waits, with no report coming, that it stopped.
    let last_line = || {
        let lines = hub.store.messages_after(&Lane::main("g"), 0, 20).unwrap();
        (lines.len(), lines.last().map(|l| l.data["groupTask"]["status"].clone()))
    };
    crate::chat::work::stop(&hub, "a", Some(&task)).expect("stopped");
    crate::chat::work::retry(&hub, "a", &task).expect("tried again");
    assert_eq!(last_line().1, Some(json!("started")));
    let before = last_line().0;
    crate::chat::work::drop_task(&hub, "a", &task).expect("dropped");
    assert_eq!(last_line(), (before + 1, Some(json!("stopped"))));

    // The host's end line, when the member said nothing: with the result's first line.
    let crew = crate::chat::work::FromGroup { id: "g".into(), name: "Crew".into() };
    let result = Some("\nPatched the redirect in auth.rs; tests pass.\n\nDetails…");
    work::ended(&hub, "a", &crew, &task, 2, "Ship the fix", work::Line::Done, result);
    let lines = hub.store.messages_after(&Lane::main("g"), 0, 20).unwrap();
    let line = lines.last().unwrap();
    assert_eq!(line.data["text"], "Finished: Ship the fix\n\nPatched the redirect in auth.rs; tests pass.");
    assert_eq!(line.data["groupTask"]["summary"], "Patched the redirect in auth.rs; tests pass.");

    // A member that left the group: the room hears nothing.
    hub.store.save_bot(&BotConfig { members: vec![], ..group }).unwrap();
    work::ended(&hub, "a", &crew, &task, 2, "Ship the fix", work::Line::Failed, None);
    assert_eq!(hub.store.messages_after(&Lane::main("g"), 0, 20).unwrap().len(), lines.len());
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_turn_end_drains_unlimited_independent_tasks_from_the_member_box() {
    let dir = std::env::temp_dir().join(format!("codync-room-drain-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("test.db")).unwrap();
    let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
    let hub = Hub::new(store, "test-host".into(), identity, "test-token".into(), 0);
    let bot_id = format!("a-{}", uuid::Uuid::new_v4());
    let own_dir = crate::agent::workspace::path(&bot_id);
    std::fs::create_dir_all(&own_dir).unwrap();
    let member = BotConfig { cwd: own_dir.to_string_lossy().into_owned(), max_threads: None, ..bot(&bot_id, "Alice") };
    hub.store.save_bot(&member).unwrap();
    let group: BotConfig = serde_json::from_value(json!({
        "id": "g", "kind": "group", "name": "Crew", "members": [bot_id], "cwd": "/tmp"
    }))
    .unwrap();
    hub.store.save_bot(&group).unwrap();
    let id = chats::id("g", &bot_id);
    let group_chat = crate::chat::work::as_side(&member, member.clone(), id.clone(), 0);
    hub.store.save_bot(&group_chat).unwrap();
    hub.set_runtime(&id, |runtime| {
        runtime.status = BotStatus::Working;
        runtime.lane = Some(Lane::main("g"));
    });
    let mut permits = Vec::new();
    while let Some(permit) = hub
        .concurrency
        .try_acquire(crate::concurrency::Priority::P0Foreground, &crate::concurrency::WorkIsolation::ReadOnlyOrChat)
    {
        permits.push(permit);
    }
    let mut added = Vec::new();
    for title in ["First", "Second"] {
        let answer =
            crate::chat::work::call(&hub, &id, "add_task", &json!({"title": title, "brief": "work", "after": null}))
                .await
                .unwrap();
        added.push(answer["taskId"].clone());
    }
    crate::chat::work::call(&hub, &id, "steer_task", &json!({"task": added[1], "how": "first"})).await.unwrap();
    let work = crate::chat::work::wire(&hub, &member);
    assert_eq!(work.as_array().unwrap().iter().filter(|row| row["status"] == "waiting").count(), 2);
    drop(permits);
    let answered =
        crate::chat::work::finished(&hub, &group_chat, crate::chat::work::Outcome::Done(Some("done".into())));
    assert!(!answered, "a group room has no task of its own");
    let work = crate::chat::work::wire(&hub, &member);
    let started = work.as_array().unwrap().iter().filter(|row| row["status"] == "working").count();
    assert_eq!(started, 2, "maxThreads=null starts independent work concurrently");
    assert!(work.as_array().unwrap().iter().all(|row| row["group"]["id"] == "g"));
    let stored: Vec<Value> = serde_json::from_str(&hub.store.kv_get(&format!("work.{bot_id}")).unwrap()).unwrap();
    assert!(stored.iter().all(|task| task["chat"]["group"]["id"] == "g" && task["after"].is_null()));
    assert!(hub.store.kv_get(&format!("work.{id}")).is_none(), "group work is neither the room's nor a side row's");
    assert!(hub.store.messages_after(&Lane::main(&bot_id), 0, 10).unwrap().is_empty());
    hub.shutdown().await;
    std::fs::remove_dir_all(&own_dir).ok();
    std::fs::remove_dir_all(dir).ok();
}

/// A report of `task` that ended with `text`.
fn report(task: &str, text: &str) -> crate::chat::work::Report {
    serde_json::from_value(json!({"task": task, "title": "Ship the fix", "outcome": {"Ok": text}, "hops": 0})).unwrap()
}

/// Saves a task row that authorizes this report's claimed destination, or a legacy row without an address.
fn persist_report(room: &Room, bot: &str, report: &crate::chat::work::Report, group: Option<&str>, address: bool) {
    let key = format!("work.{bot}");
    let mut task = json!({
        "id": report.task,
        "title": report.title,
        "brief": "brief",
        "status": "done",
        "order": 0,
        "createdAt": 1,
        "endedAt": 2,
        "report": report,
        "executionRound": report.round,
    });
    if let Some(group) = group {
        task["chat"] = json!({"group": {"id": group, "name": "Crew"}});
        if address {
            task["address"] = json!({"scope": "group", "bot": bot, "group": group});
        }
    } else if address {
        task["address"] = json!({"scope": "foreground", "bot": bot});
    }
    room.hub.store.kv_set(&key, &json!([task]).to_string()).expect("persist task outbox");
}

fn persist_group_report(room: &Room, bot: &str, report: &crate::chat::work::Report) {
    persist_report(room, bot, report, Some(&room.group), true);
}

#[tokio::test]
async fn a_report_comes_back_to_the_group_and_its_explicit_mentions_relay() {
    let room = Room::with(&["a", "b", "c"]);
    let main = Lane::main(&room.group);
    let crew = crate::chat::work::FromGroup { id: room.group.clone(), name: "Crew".into() };
    let first = report("t1", "Done. SPEAK_NAME_B");
    persist_group_report(&room, "a", &first);
    speak::report(&room.hub, "a", &crew, first);
    room.until(|| room.replies(&main).len() >= 3, "a speaks and b, c relay").await;
    room.settle().await;
    let said = room.replies(&main);
    assert_eq!(said[0], ("a".to_owned(), "@b take a look".to_owned()), "the member tells the room: {said:?}");
    assert_eq!(said[1], ("b".to_owned(), "@c your turn".to_owned()), "who it named relays: {said:?}");
    assert_eq!(said[2], ("c".to_owned(), "c done".to_owned()), "b's explicit @c answer: {said:?}");
    assert_eq!(said.len(), 3, "the report's explicit @-mention relay stops when there is no new @: {said:?}");
    assert!(room.asked("c"), "c was asked");
    let prompts = std::fs::read_to_string(room.dir.join("a").join("prompts.jsonl")).unwrap();
    assert!(prompts.contains("Your task \\\"Ship the fix\\\" (t1) finished"), "the report reached it: {prompts}");
    // Its own chat got neither the report nor a word of it.
    assert!(room.hub.store.messages_after(&Lane::main("a"), 0, 100).unwrap().is_empty());
    assert!(room.replies(&main).iter().all(|(_, t)| !t.starts_with("Finished")), "no host line when it spoke");

    // Nothing to say: the room still sees the task end, from the host.
    let silent = report("t2", "SPEAK_SILENT");
    persist_group_report(&room, "a", &silent);
    speak::report(&room.hub, "a", &crew, silent);
    room.until(
        || room.hub.store.messages_after(&main, 0, 100).unwrap().iter().any(|e| e.data["groupTask"]["task"] == "t2"),
        "the host's line",
    )
    .await;
    let line = room.hub.store.messages_after(&main, 0, 100).unwrap().pop().unwrap();
    assert_eq!(line.data["groupTask"]["status"], "done");
    room.shutdown().await;
}

#[tokio::test]
async fn invalid_group_reports_never_queue_or_write_a_result_line() {
    let room = Room::with(&["a", "b"]);
    let cases = [
        ("cross-group", "a", "a", Some("other-group"), true, room.group.as_str(), 0, 0),
        ("private", "a", "a", None, true, room.group.as_str(), 0, 0),
        ("missing-address", "a", "a", Some(room.group.as_str()), false, room.group.as_str(), 0, 0),
        ("stale-round", "a", "a", Some(room.group.as_str()), true, room.group.as_str(), 0, 1),
        ("cross-bot", "a", "b", Some(room.group.as_str()), true, room.group.as_str(), 0, 0),
    ];
    for (id, owner_bot, routed_bot, task_group, address, target_group, task_round, report_round) in cases {
        let saved = crate::chat::work::Report { round: task_round, ..report(id, "must not be delivered") };
        persist_report(&room, owner_bot, &saved, task_group, address);
        let claimed = crate::chat::work::FromGroup { id: target_group.into(), name: "Crew".into() };
        let attempted = crate::chat::work::Report { round: report_round, ..saved.clone() };
        speak::report(&room.hub, routed_bot, &claimed, attempted.clone());
        assert!(!room.hub.groups.reports_waiting(&claimed.id, routed_bot), "{id} must not be queued");

        // The fallback path too: a dropped turn hands its reports on, and an invalid one stays pending there as well.
        let speak = speak::Speak { member: routed_bot.into(), why: speak::Why::Reports(vec![attempted]) };
        speak::dropped(&room.hub, &room.group, vec![speak]);
        assert!(
            room.hub.store.messages_after(&Lane::main(&room.group), 0, 100).unwrap().is_empty(),
            "{id} must not write a result"
        );
        assert!(
            room.hub.store.messages_after(&Lane::main(routed_bot), 0, 100).unwrap().is_empty(),
            "{id} must not reach the member's own chat"
        );
        let rows: Value =
            serde_json::from_str(&room.hub.store.kv_read(&format!("work.{owner_bot}")).unwrap().unwrap()).unwrap();
        assert!(rows[0]["report"].is_object(), "{id} must remain pending");
    }
    room.shutdown().await;
}

#[tokio::test]
async fn dropped_failed_group_report_stays_in_group_and_acknowledges_only_after_group_line() {
    let room = Room::with(&["a"]);
    let mut failure = report("t-failed", "");
    failure.outcome = Err("Private failure details stay group-scoped".into());
    persist_group_report(&room, "a", &failure);
    let speak = speak::Speak { member: "a".into(), why: speak::Why::Reports(vec![failure.clone()]) };
    speak::dropped(&room.hub, &room.group, vec![speak]);
    let main = Lane::main(&room.group);
    let rows = room.hub.store.messages_after(&main, 0, 100).expect("group transcript");
    assert!(rows.iter().any(|entry| {
        entry.data["groupTask"]["task"] == failure.task
            && entry.data["groupTask"]["status"] == "failed"
            && entry.data["groupTask"]["summary"] == "Private failure details stay group-scoped"
    }));
    assert!(
        room.hub.store.messages_after(&Lane::main("a"), 0, 100).expect("own transcript").is_empty(),
        "a dropped group report must not leak into Own"
    );
    let saved: Value = serde_json::from_str(&room.hub.store.kv_read("work.a").unwrap().unwrap()).unwrap();
    assert!(saved[0]["report"].is_null(), "successful group line acknowledges the durable report");
    // Replaying the outbox after a crash between insertion and acknowledgment adds no duplicate.
    let replay = speak::Speak { member: "a".into(), why: speak::Why::Reports(vec![failure.clone()]) };
    speak::dropped(&room.hub, &room.group, vec![replay]);
    let replayed = room.hub.store.messages_after(&main, 0, 100).unwrap();
    assert_eq!(replayed.iter().filter(|entry| entry.data["groupTask"]["task"] == failure.task).count(), 1);
    room.shutdown().await;
}

#[tokio::test]
async fn group_stop_cancels_queued_user_messages() {
    let room = Room::new();
    let main = Lane::main(&room.group);

    room.send("@a BLOCK hold", None).await;
    room.until(|| room.hub.runtime(&room.thread("a")).status == BotStatus::Working, "a is running").await;

    let queued = room.send("@b should be cancelled by stop", None).await;
    assert_eq!(queued.data["status"], "queued");

    crate::api::dispatch(&room.hub, &Caller::Local, "stop", json!({"botId": room.group})).await.unwrap();
    room.settle().await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let stopped = room.hub.store.entry(&queued.id).unwrap();
    assert_eq!(stopped.data["status"], "cancelled");
    assert!(stopped.data["removed"].is_null(), "stop cancels without marking removed");
    assert!(!room.asked("b"), "queued message must not execute after stop");
    assert_eq!(room.replies(&main), Vec::<(String, String)>::new());
    room.shutdown().await;
}

#[tokio::test]
async fn a_report_waits_for_the_running_room_turn_and_the_users_next_message_keeps_it_in_group() {
    let room = Room::new();
    let main = Lane::main(&room.group);
    let crew = crate::chat::work::FromGroup { id: room.group.clone(), name: "Crew".into() };
    // `a` holds the room turn (BLOCK) while its report arrives: it waits.
    room.send("@a BLOCK", None).await;
    room.until(|| room.hub.runtime(&room.thread("a")).status == BotStatus::Working, "a works").await;
    let first = report("t1", "Fixed it");
    persist_group_report(&room, "a", &first);
    speak::report(&room.hub, "a", &crew, first);
    assert!(room.replies(&main).is_empty(), "the report waits its turn");

    // The user writes: a queued report stays in its owning group as a durable task line.
    room.send("@b hello", None).await;
    // b's prompt shows the room's BLOCK too.
    for member in ["a", "b"] {
        std::fs::write(room.dir.join(member).join("release"), "").unwrap();
    }
    room.settle().await;
    assert!(room.hub.store.messages_after(&Lane::main("a"), 0, 100).unwrap().is_empty(), "no Own leak");
    let lines = room.hub.store.messages_after(&main, 0, 100).unwrap();
    assert!(lines.iter().any(|e| e.data["groupTask"]["task"] == "t1" && e.data["groupTask"]["status"] == "done"));

    // A member that left the group: a group-scoped report is not moved into its own chat.
    room.hub.update_bot(&json!({"id": room.group, "members": ["b"]})).unwrap();
    let before = room.hub.store.messages_after(&Lane::main("a"), 0, 100).unwrap().len();
    let orphan = report("t2", "Also fixed");
    persist_group_report(&room, "a", &orphan);
    speak::report(&room.hub, "a", &crew, orphan);
    assert_eq!(
        room.hub.store.messages_after(&Lane::main("a"), 0, 100).unwrap().len(),
        before,
        "group work must not enter the private chat"
    );
    room.shutdown().await;
}

#[tokio::test]
async fn group_directed_mentions_route_strictly_without_broadcast_fallback() {
    let room = Room::new();
    // This is a routing test: give both explicitly named members a slot so the second prompt isn't serialized after
    // the first member's reply and interpreted by the fixture as a pass.
    room.hub.store.kv_set(&format!("group_meta:{}", room.group), &json!({"maxConcurrency": 2}).to_string()).unwrap();
    let main = Lane::main(&room.group);

    // Local API send with explicit `mentions` + `directed: true`: structured and prose mentions are combined.
    let res = crate::api::dispatch(
        &room.hub,
        &Caller::Local,
        "send",
        json!({
            "botId": room.group,
            "text": "@a actually routed to b",
            "mentions": ["b"],
            "directed": true,
        }),
    )
    .await
    .unwrap();
    assert_eq!(res["entry"]["data"]["mentions"], json!(["b"]));
    assert_eq!(res["entry"]["data"]["directed"], json!(true));
    assert_eq!(res["entry"]["data"]["route"]["targets"], json!(["a", "b"]));
    assert_eq!(res["entry"]["data"]["route"]["explicit"], json!(true));

    room.until(|| room.replies(&main).len() == 2, "both structured and body-mentioned members reply").await;
    room.settle().await;
    let mut replies = room.replies(&main);
    replies.sort();
    assert_eq!(replies, [("a".to_owned(), "reply: group".to_owned()), ("b".to_owned(), "reply: group".to_owned())]);
    assert!(room.asked("a"), "the body mention is also honored alongside structured mentions");
    assert!(room.asked("b"), "the structured mention is honored alongside body mentions");

    // Invalid mention target with `directed: true` fails loudly instead of silently broadcasting.
    let err = crate::api::dispatch(
        &room.hub,
        &Caller::Local,
        "send",
        json!({
            "botId": room.group,
            "text": "@ghost hello",
            "mentions": ["ghost@nowhere"],
            "directed": true,
        }),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("unknown mention target"), "{err}");

    // Remote disambiguation with `mentions: ["chief@macbook-pro"], directed: true` via API + responders.
    let remote_group = room
        .hub
        .create_bot(
            serde_json::from_value(json!({
                "id": "",
                "kind": "group",
                "name": "Remote Crew",
                "members": ["a", "chief@oracle-sj-node", "chief@macbook-pro"],
            }))
            .unwrap(),
        )
        .unwrap();
    let remote_group_id = remote_group["id"].as_str().unwrap().to_owned();
    // Save (do not spawn remote dial) or verify responders directly with the saved entry from POST send:
    let cfg = room.hub.store.bot(&remote_group_id).unwrap().unwrap().config;
    let directed_entry = Entry {
        id: "e-directed".into(),
        seq: 1,
        bot_id: remote_group_id.clone(),
        rev: 1,
        kind: "user".into(),
        turn: 1,
        data: json!({
            "text": "@chief check",
            "mentions": ["chief@macbook-pro"],
            "directed": true,
        }),
        created_at: 0,
        updated_at: 0,
    };
    let remote = |id: &str, name: &str| -> GroupMember {
        let address = id.parse::<codync_network::Address>().unwrap();
        GroupMember {
            id: id.to_owned(),
            name: name.to_owned(),
            description: String::new(),
            skills: Vec::new(),
            lead: false,
            kind: MemberKind::Remote { address, target: None },
        }
    };
    let group_members = [
        GroupMember::local(bot("a", "Alice")),
        remote("chief@oracle-sj-node", "Chief"),
        remote("chief@macbook-pro", "Chief"),
    ];
    let picked: Vec<String> = responders(&group_members, &[directed_entry], ReplyPolicy::Auto, "")
        .into_iter()
        .map(|m| m.id.clone())
        .collect();
    assert_eq!(picked, ["chief@macbook-pro"], "must not wake chief@oracle-sj-node");
    assert_eq!(cfg.members.len(), 3);
    room.shutdown().await;
}

#[tokio::test]
async fn the_groups_stop_keeps_a_waiting_report_in_its_group() {
    let room = Room::new();
    let main = Lane::main(&room.group);
    let crew = crate::chat::work::FromGroup { id: room.group.clone(), name: "Crew".into() };
    room.send("@a BLOCK", None).await;
    room.until(|| room.hub.runtime(&room.thread("a")).status == BotStatus::Working, "a works").await;
    let first = report("t1", "Fixed it");
    persist_group_report(&room, "a", &first);
    speak::report(&room.hub, "a", &crew, first);
    stop(&room.hub, &room.group);
    std::fs::write(room.dir.join("a").join("release"), "").unwrap();
    room.settle().await;
    assert!(room.hub.store.messages_after(&Lane::main("a"), 0, 100).unwrap().is_empty(), "no Own leak");
    let lines = room.hub.store.messages_after(&main, 0, 100).unwrap();
    assert!(lines.iter().any(|e| e.data["groupTask"]["task"] == "t1" && e.data["groupTask"]["status"] == "done"));
    room.shutdown().await;
}

#[tokio::test]
async fn a_waiting_group_follow_up_is_cancelled_by_the_users_message_or_stop() {
    let room = Room::new();
    let follow_ups = || room.hub.routines.list("a")["followUps"].as_array().map_or(0, Vec::len);
    let cancelled = |note: &str| {
        let text = format!("Follow-up cancelled: {note}");
        room.hub.store.history(&room.group, i64::MAX, 100).unwrap().iter().any(|e| e.data["text"] == text.as_str())
    };
    for (note, by_stop) in [("Check the build", false), ("Check the deploy", true)] {
        room.send("@a BLOCK", None).await;
        room.until(|| room.hub.runtime(&room.thread("a")).status == BotStatus::Working, "a works").await;
        room.hub.routines.due_for_test(&room.hub, "a", Some(&room.group), note);
        assert_eq!(follow_ups(), 1, "it waits for the running room turn");
        if by_stop {
            stop(&room.hub, &room.group);
        } else {
            room.send("@b hello", None).await;
        }
        assert_eq!(follow_ups(), 0, "dropped");
        assert!(cancelled(note), "the group says so");
        // b's prompt shows the room's BLOCK too.
        for member in ["a", "b"] {
            std::fs::write(room.dir.join(member).join("release"), "").unwrap();
        }
        room.settle().await;
        for member in ["a", "b"] {
            std::fs::remove_file(room.dir.join(member).join("release")).ok();
        }
    }
    assert!(room.hub.store.messages_after(&Lane::main("a"), 0, 100).unwrap().is_empty(), "its own chat ran none");
    room.shutdown().await;
}

#[tokio::test]
async fn a_follow_up_set_in_the_group_comes_back_there() {
    let room = Room::with(&["a", "b", "c"]);
    let main = Lane::main(&room.group);
    room.hub.routines.due_for_test(&room.hub, "b", Some(&room.group), "Check the build");
    room.until(|| !room.replies(&main).is_empty(), "the owning member speaks up in the group").await;
    room.settle().await;
    assert_eq!(room.replies(&main), [("b".to_owned(), "Told the room".to_owned())]);
    let prompts = std::fs::read_to_string(room.dir.join("b").join("prompts.jsonl")).unwrap();
    assert!(prompts.contains("Follow-up you set for yourself"), "{prompts}");
    let notices = room.hub.store.history(&room.group, i64::MAX, 100).unwrap();
    assert!(notices.iter().any(|e| e.data["text"] == "Follow-up · Check the build"), "its line is the group's");
    // Its own chat heard nothing of it.
    assert!(room.hub.store.messages_after(&Lane::main("b"), 0, 100).unwrap().is_empty());
    room.shutdown().await;
}

#[tokio::test]
async fn a_group_follow_up_wakes_its_owner_after_a_targeted_steer() {
    use crate::concurrency::{Priority, WorkIsolation};
    use std::future::Future;
    use std::task::Poll;

    let room = Room::with(&["a", "b", "c"]);
    let lane = Lane::main(&room.group);
    room.hub.add_entry(&lane, EntryKind::User, 1, &json!({"text": "@a BLOCK hold"})).unwrap();
    let (turn, _) = room.hub.groups.start(&lane);
    let epoch = turn.epoch;
    let mut asked = HashMap::new();
    // Step the coordinator while the owner actor stays active; pause its follow-up at the governor.
    room.hub.groups.set_member_timeout(Duration::from_millis(200));
    run(&room.hub, &room.group, &lane, &turn, &mut asked).await.unwrap();
    room.until(|| room.dir.join("a/blocked").exists(), "owner reached the fixture barrier").await;
    assert_eq!(room.hub.runtime(&room.thread("a")).status, BotStatus::Working);
    room.hub.groups.set_member_timeout(WAIT);
    let queued =
        room.hub.add_entry(&lane, EntryKind::User, 2, &json!({"text": "@a urgent", "status": "queued"})).unwrap();
    assert!(room.hub.groups.enqueue_if_running(&lane, &queued.id, false).unwrap().is_empty());
    assert_eq!(room.hub.groups.queued_candidates(&room.group, &lane, epoch), std::slice::from_ref(&queued.id));
    assert!(room.hub.groups.is_member_current(&lane, epoch, "a", 0));

    // Exercise the follow-up while its owner is active in this epoch.
    room.hub.routines.due_for_test(&room.hub, "a", Some(&room.group), "Check after steering");
    assert_eq!(room.hub.routines.list("a")["followUps"].as_array().unwrap().len(), 1);
    let speak = room.hub.groups.take_speak_for_coordinator(&room.group, epoch).unwrap();
    {
        let mut permits = Vec::new();
        while let Some(permit) =
            room.hub.concurrency.try_acquire(Priority::P0Foreground, &WorkIsolation::ReadOnlyOrChat)
        {
            permits.push(permit);
        }
        let speaking = speak::run(&room.hub, &room.group, &lane, epoch, speak, &mut asked);
        tokio::pin!(speaking);
        std::future::poll_fn(|cx| {
            assert!(speaking.as_mut().poll(cx).is_pending(), "follow-up waits for a governor permit");
            Poll::Ready(())
        })
        .await;
        assert_eq!(room.hub.concurrency.status().waiting_count, 1);
        assert!(room.hub.routines.list("a")["followUps"].as_array().unwrap().is_empty(), "consumed once");
        assert_eq!(room.hub.routines.follow_up_chain("a"), Some(0));
        let notices = room.hub.store.history(&room.group, i64::MAX, 100).unwrap();
        assert_eq!(notices.iter().filter(|e| e.data["text"] == "Follow-up · Check after steering").count(), 1);
        assert!(
            !std::fs::read_to_string(room.dir.join("a/prompts.jsonl"))
                .unwrap()
                .contains("Follow-up you set for yourself")
        );

        crate::api::dispatch(&room.hub, &Caller::Local, "steer", json!({"botId": room.group, "entryId": queued.id}))
            .await
            .unwrap();
        assert!(room.hub.groups.current(&lane, epoch), "targeted steer must not restart the room");
        assert!(
            !room.hub.groups.is_member_current(&lane, epoch, "a", 0),
            "targeted steer increments only owner generation"
        );
        assert!(room.hub.groups.is_member_current(&lane, epoch, "a", 1));
        assert!(room.hub.groups.is_member_current(&lane, epoch, "b", 0));
        assert_eq!(room.hub.groups.queued_candidates(&room.group, &lane, epoch), Vec::<String>::new());
        assert!(room.hub.groups.pending_members(&room.group, epoch).contains("a"));
        assert_eq!(room.hub.store.entry(&queued.id).unwrap().data["status"], "sent");
        room.until(
            || room.hub.runtime(&room.thread("a")).status == BotStatus::Idle,
            "steer cancels the old owner turn",
        )
        .await;
        std::fs::write(room.dir.join("a/release"), "go").unwrap();
        drop(permits);
        tokio::time::timeout(WAIT, speaking.as_mut()).await.expect("follow-up finishes").unwrap();
        assert_eq!(room.hub.routines.follow_up_chain("a"), None);
        let prompts = std::fs::read_to_string(room.dir.join("a/prompts.jsonl")).unwrap();
        assert_eq!(
            prompts.lines().filter(|line| line.contains("Follow-up you set for yourself")).count(),
            1,
            "the consumed follow-up must actually reach its owner's agent: {prompts}"
        );
        assert_eq!(room.replies(&lane), [("a".to_owned(), "Told the room".to_owned())]);
    }
    run_coordinator(&room.hub, &room.group, &lane, epoch).await.unwrap();
    room.settle().await;
    assert!(!room.hub.groups.is_running(&room.group));
    assert!(room.hub.groups.pending_members(&room.group, epoch).is_empty());
    assert_eq!(room.hub.groups.inflight_len(&room.group), 0);
    assert_eq!(room.hub.concurrency.status().waiting_count, 0);
    assert!(room.hub.store.messages_after(&Lane::main("a"), 0, 100).unwrap().is_empty());
    assert!(!room.asked("b") && !room.asked("c"));
    room.shutdown().await;
}

#[tokio::test]
async fn message_bot_is_refused_in_a_group_chat_with_the_way_to_ask() {
    let room = Room::new();
    let chat = room.thread("a");
    chats::sync(&room.hub, &room.group, &room.hub.store.bot("a").unwrap().unwrap().config).unwrap();
    let refused = crate::chat::work::acting_as(&room.hub, &chat, "message_bot").unwrap_err().to_string();
    assert!(refused.contains("@-mention"), "{refused}");
    for tool in ["list_bots", "follow_up", "list_routines"] {
        assert_eq!(crate::chat::work::acting_as(&room.hub, &chat, tool).unwrap(), "a", "{tool} acts as its bot");
    }
    room.shutdown().await;
}

#[test]
fn group_cited_honors_structured_mentions_in_later_rounds() {
    let members = [
        GroupMember::local(bot("a", "Alice")),
        GroupMember::local(bot("b", "Bob")),
        GroupMember::local(bot("c", "Cara")),
    ];
    let asked = HashMap::new();

    // Agent entry with structured `mentions: ["b"]` and no `@` in text still wakes `b`.
    let agent_structured = Entry {
        id: "e2".into(),
        seq: 2,
        bot_id: "g".into(),
        rev: 1,
        kind: "agent".into(),
        turn: 1,
        data: json!({"author": "a", "text": "handing off to you", "mentions": ["b"]}),
        created_at: 0,
        updated_at: 0,
    };
    let picked: Vec<String> =
        cited(&members, &[said("hi"), agent_structured], &asked).into_iter().map(|m| m.id.clone()).collect();
    assert_eq!(picked, ["b"]);

    // When `directed: true` and `mentions` is non-empty, stray `@cara` in prose does not wake `c`.
    let agent_directed = Entry {
        id: "e3".into(),
        seq: 3,
        bot_id: "g".into(),
        rev: 1,
        kind: "agent".into(),
        turn: 1,
        data: json!({
            "author": "a",
            "text": "unlike @cara said, over to Bob",
            "mentions": ["b"],
            "directed": true,
        }),
        created_at: 0,
        updated_at: 0,
    };
    let picked_directed: Vec<String> =
        cited(&members, &[said("hi"), agent_directed], &asked).into_iter().map(|m| m.id.clone()).collect();
    assert_eq!(picked_directed, ["b", "c"]);
}

#[test]
fn a_members_task_line_asks_nobody_into_the_room() {
    let members = [GroupMember::local(bot("a", "Alice")), GroupMember::local(bot("b", "Bob"))];
    let line = |text: &str, seq: i64| Entry {
        seq,
        kind: "agent".into(),
        data: json!({"text": text, "author": "a", "final": true, "groupTask": {"bot": "a", "status": "started"}}),
        ..said(text)
    };
    let ids = |found: Vec<&GroupMember>| -> Vec<String> { found.into_iter().map(|b| b.id.clone()).collect() };
    let asked =
        ids(responders(&members, &[said("@alice go"), line("Started: Ask @Bob about @all", 2)], ReplyPolicy::Auto, ""));
    assert_eq!(asked, ["a"], "a task's title names nobody");
    let cited_ids = ids(cited(&members, &[said("hi"), line("Finished: @Bob check @all", 2)], &HashMap::new()));
    assert_eq!(cited_ids, Vec::<String>::new(), "nor does its result");
}

impl Room {
    async fn settle_members(&self, member_ids: &[&str]) {
        tokio::time::timeout(WAIT, async {
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let idle = member_ids
                    .iter()
                    .flat_map(|&b| [b.to_owned(), self.thread(b)])
                    .all(|id| self.hub.runtime(&id).status == BotStatus::Idle);
                if idle && self.hub.bots_json(0).unwrap().iter().all(|b| b["status"] == "idle") {
                    break;
                }
            }
        })
        .await
        .expect("all room members settle");
    }
}

#[tokio::test]
async fn rule_d_idle_target_with_free_slot_sends_immediately_and_busy_target_queues() {
    let room = Room::with(&["a", "b", "c"]);
    let main = Lane::main(&room.group);
    room.hub.store.kv_set(&format!("group_meta:{}", room.group), &json!({"maxConcurrency": 2}).to_string()).unwrap();

    let first = room.send("@a BLOCK first", None).await;
    assert_eq!(first.data["status"], "sent");
    room.until(|| room.hub.runtime(&room.thread("a")).status == BotStatus::Working, "a is running").await;

    // Rule d: a is running (1/2 slots used), b is idle -> @b enters directly as `sent` and runs alongside a.
    std::fs::write(room.dir.join("b/release"), "go").unwrap();
    let second = room.send("@b second_immediate", None).await;
    assert_eq!(second.data["status"], "sent", "idle target with free slot must bypass queue");

    // Rule d: a is busy -> @a enters `queued` even though a concurrency slot is free.
    let third = room.send("@a third_for_busy_a", None).await;
    assert_eq!(third.data["status"], "queued", "busy target itself must queue until free");

    room.until(
        || room.replies(&main).iter().any(|(who, _)| who == "b"),
        "idle b answers immediately while a keeps running",
    )
    .await;
    assert_eq!(room.hub.runtime(&room.thread("a")).status, BotStatus::Working, "a was never interrupted");
    assert_eq!(
        std::fs::read_to_string(room.dir.join("a/prompts.jsonl")).unwrap().lines().count(),
        1,
        "queued message for busy a waits until a finishes turn 1"
    );

    std::fs::write(room.dir.join("a/release"), "go").unwrap();
    room.until(|| room.replies(&main).len() == 3, "a finishes turn 1 then drains queued turn 2").await;
    room.settle_members(&["a", "b", "c"]).await;

    assert_eq!(room.hub.store.entry(&third.id).unwrap().data["status"], "sent");
    assert_eq!(std::fs::read_to_string(room.dir.join("a/prompts.jsonl")).unwrap().lines().count(), 2);
    room.shutdown().await;
}

#[tokio::test]
async fn rule_c_freed_slot_immediately_backfills_idle_queued_target_without_waiting_for_slow_member() {
    let room = Room::with(&["a", "b", "c"]);
    let main = Lane::main(&room.group);
    room.hub.store.kv_set(&format!("group_meta:{}", room.group), &json!({"maxConcurrency": 2}).to_string()).unwrap();

    let m_a = room.send("@a BLOCK fast_a", None).await;
    let m_c = room.send("@c BLOCK slow_c", None).await;
    assert_eq!(m_a.data["status"], "sent");
    assert_eq!(m_c.data["status"], "sent");
    room.until(
        || {
            room.hub.runtime(&room.thread("a")).status == BotStatus::Working
                && room.hub.runtime(&room.thread("c")).status == BotStatus::Working
        },
        "a and c fill both concurrency slots",
    )
    .await;

    // Both slots full: first queued msg targets busy `c`, second targets idle `b`.
    let q_c = room.send("@c queued_for_c", None).await;
    let q_b = room.send("@b queued_for_b", None).await;
    assert_eq!(q_c.data["status"], "queued");
    assert_eq!(q_b.data["status"], "queued");

    // Release `a` and allow `b`, while keeping `c` blocked!
    std::fs::write(room.dir.join("b/release"), "go").unwrap();
    std::fs::write(room.dir.join("a/release"), "go").unwrap();

    // Rule c: freeing `a`'s slot must immediately backfill idle `b` (even behind queued `@c`) without waiting for `c`.
    room.until(
        || room.replies(&main).iter().any(|(who, _)| who == "b"),
        "b backfills freed slot before slow c finishes",
    )
    .await;
    assert_eq!(room.hub.runtime(&room.thread("c")).status, BotStatus::Working, "slow c is still running");
    assert_eq!(room.hub.store.entry(&q_b.id).unwrap().data["status"], "sent");
    assert_eq!(room.hub.store.entry(&q_c.id).unwrap().data["status"], "queued");

    std::fs::write(room.dir.join("c/release"), "go").unwrap();
    room.until(|| room.replies(&main).len() == 4, "c finishes slow turn then drains queued_for_c").await;
    room.settle_members(&["a", "b", "c"]).await;
    assert_eq!(room.hub.store.entry(&q_c.id).unwrap().data["status"], "sent");
    room.shutdown().await;
}

#[tokio::test]
async fn rule_c_round_two_mention_starts_immediately_when_slot_frees_without_waiting_for_slow_peer() {
    let room = Room::with(&["a", "b", "c"]);
    room.hub.store.kv_set(&format!("group_meta:{}", room.group), &json!({"maxConcurrency": 2}).to_string()).unwrap();

    // Allow `a` and `b` not to block on the historical `BLOCK` keyword from `c`'s prompt.
    std::fs::write(room.dir.join("a/release"), "go").unwrap();
    std::fs::write(room.dir.join("b/release"), "go").unwrap();
    room.send("@c BLOCK slow_peer", None).await;
    room.until(|| room.hub.runtime(&room.thread("c")).status == BotStatus::Working, "c starts slow turn").await;

    // `a` answers fast with `@b over to you` (PING) and frees its slot -> `b` starts round 2 immediately while `c` is still busy.
    room.send("@a PING", None).await;
    room.until(
        || {
            room.hub.runtime(&room.thread("c")).status == BotStatus::Working
                && room.dir.join("b/prompts.jsonl").exists()
        },
        "b starts round-2 mention while slow c is still working",
    )
    .await;
    assert_eq!(room.hub.runtime(&room.thread("c")).status, BotStatus::Working);

    std::fs::write(room.dir.join("c/release"), "go").unwrap();
    room.settle_members(&["a", "b", "c"]).await;
    room.shutdown().await;
}

#[test]
fn rule_b_steer_target_priority_follows_admin_lead_mention_first_and_never_broadcasts() {
    let mut lead_bot = bot("b", "Bob");
    lead_bot.lead = true;
    let with_lead =
        [GroupMember::local(bot("a", "Alice")), GroupMember::local(lead_bot), GroupMember::local(bot("c", "Cara"))];
    let without_lead = [
        GroupMember::local(bot("a", "Alice")),
        GroupMember::local(bot("b", "Bob")),
        GroupMember::local(bot("c", "Cara")),
    ];

    // 1. Configured admin wins over lead and @mentions.
    let mut entry = said("@alice hurry");
    entry.data["route"] = json!(route::admit(&with_lead, EntryKind::User, &entry.data, "", false));
    assert_eq!(resolve_steer_targets(&with_lead, "c", &entry), ["c"]);
    // 2. Missing/invalid admin falls back to lead bot.
    assert_eq!(resolve_steer_targets(&with_lead, "", &entry), ["b"]);
    assert_eq!(resolve_steer_targets(&with_lead, "gone", &entry), ["b"]);
    // 3. No admin and no lead -> specifically @-mentioned member(s) in this message.
    let mut entry = said("@cara hurry");
    entry.data["route"] = json!(route::admit(&without_lead, EntryKind::User, &entry.data, "", false));
    assert_eq!(resolve_steer_targets(&without_lead, "", &entry), ["c"]);
    let mut directed = said("@a actually c");
    directed.data["mentions"] = json!(["c"]);
    directed.data["directed"] = json!(true);
    directed.data["route"] = json!(route::admit(&without_lead, EntryKind::User, &directed.data, "", false));
    assert_eq!(resolve_steer_targets(&without_lead, "", &directed), ["a", "c"]);
    // 4. No admin, no lead, and no specific mention (or @all) -> first member only (never all members).
    assert_eq!(resolve_steer_targets(&without_lead, "", &said("change direction")), ["a"]);
    assert_eq!(resolve_steer_targets(&without_lead, "", &said("@all change direction")), ["a"]);
}

#[tokio::test]
async fn rule_b_steer_cancels_only_configured_admin_and_leaves_non_admin_running() {
    let room = Room::with(&["a", "b", "c"]);
    let main = Lane::main(&room.group);
    room.hub
        .store
        .kv_set(&format!("group_meta:{}", room.group), &json!({"adminId": "b", "maxConcurrency": 2}).to_string())
        .unwrap();

    room.send("@a BLOCK work_a", None).await;
    room.send("@b BLOCK work_b", None).await;
    room.until(
        || {
            room.hub.runtime(&room.thread("a")).status == BotStatus::Working
                && room.hub.runtime(&room.thread("b")).status == BotStatus::Working
        },
        "both a (non-admin) and b (admin) are working",
    )
    .await;

    // Slots full (2/2): even though message mentions `@c`, admin `b` owns steer routing.
    let queued = room.send("@c steer direction", None).await;
    assert_eq!(queued.data["status"], "queued");

    crate::api::dispatch(&room.hub, &Caller::Local, "steer", json!({"botId": room.group, "entryId": queued.id}))
        .await
        .unwrap();
    assert_eq!(room.hub.store.entry(&queued.id).unwrap().data["status"], "sent");

    // Admin `b`'s previous turn is cancelled and `b` gets the steered prompt; non-admin `a` keeps running untouched.
    room.until(
        || std::fs::read_to_string(room.dir.join("b/prompts.jsonl")).unwrap_or_default().lines().count() == 2,
        "admin b receives steered turn",
    )
    .await;
    assert_eq!(room.hub.runtime(&room.thread("a")).status, BotStatus::Working, "non-admin a stays Working");
    assert_eq!(std::fs::read_to_string(room.dir.join("a/prompts.jsonl")).unwrap().lines().count(), 1);
    assert!(!room.asked("c"), "c was not dispatched because admin b took the steer");

    std::fs::write(room.dir.join("b/release"), "go").unwrap();
    room.until(|| room.replies(&main) == [("b".to_owned(), "reply: group".to_owned())], "b finishes steered reply")
        .await;
    assert_eq!(room.hub.runtime(&room.thread("a")).status, BotStatus::Working, "a still untouched after b finishes");

    std::fs::write(room.dir.join("a/release"), "go").unwrap();
    room.settle_members(&["a", "b", "c"]).await;
    assert_eq!(
        room.replies(&main),
        [("b".to_owned(), "reply: group".to_owned()), ("a".to_owned(), "reply: group".to_owned())]
    );
    room.shutdown().await;
}

#[tokio::test]
async fn explicit_stop_cancels_all_concurrent_members_and_clears_all_queued_entries() {
    let room = Room::with(&["a", "b", "c"]);
    let main = Lane::main(&room.group);
    room.hub.store.kv_set(&format!("group_meta:{}", room.group), &json!({"maxConcurrency": 2}).to_string()).unwrap();

    room.send("@a BLOCK hold_a", None).await;
    room.send("@b BLOCK hold_b", None).await;
    room.until(
        || {
            room.hub.runtime(&room.thread("a")).status == BotStatus::Working
                && room.hub.runtime(&room.thread("b")).status == BotStatus::Working
        },
        "both a and b working",
    )
    .await;

    let q1 = room.send("@c queued_1", None).await;
    let q2 = room.send("@a queued_2", None).await;
    assert_eq!(q1.data["status"], "queued");
    assert_eq!(q2.data["status"], "queued");

    crate::api::dispatch(&room.hub, &Caller::Local, "stop", json!({"botId": room.group})).await.unwrap();
    room.settle_members(&["a", "b", "c"]).await;

    assert_eq!(room.hub.store.entry(&q1.id).unwrap().data["status"], "cancelled");
    assert_eq!(room.hub.store.entry(&q2.id).unwrap().data["status"], "cancelled");
    assert!(!room.asked("c"), "queued message for c must not run after explicit stop");
    assert!(room.replies(&main).is_empty(), "explicit stop cancels all in-flight replies");
    room.shutdown().await;
}

#[test]
fn ask_priority_promotes_explicit_mentions_replies_and_steers_to_p0() {
    let dir = std::env::temp_dir().join(format!("codync-ask-prio-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let hub = Hub::new(
        store,
        "test".into(),
        crate::remote::identity::Identity::load_or_create(&dir).unwrap(),
        "tok".into(),
        0,
    );
    let lane = Lane::main("g1");
    let member_a = GroupMember::local(bot("a", "Alice"));
    let member_b = GroupMember::local(bot("b", "Bob"));

    let mention_entry = hub.store.insert_entry(&lane, EntryKind::User, 1, &json!({"text": "@alice check"})).unwrap();
    let broadcast_entry =
        hub.store.insert_entry(&lane, EntryKind::User, 2, &json!({"text": "hello everyone"})).unwrap();
    let all_entry = hub.store.insert_entry(&lane, EntryKind::User, 3, &json!({"text": "@all please look"})).unwrap();
    let reply_entry = hub
        .store
        .insert_entry(&lane, EntryKind::User, 4, &json!({"text": "why?", "replyTo": {"id": "m1", "author": "b"}}))
        .unwrap();
    for (entry_id, text) in [
        (&mention_entry.id, "@alice check"),
        (&broadcast_entry.id, "hello everyone"),
        (&all_entry.id, "@all please look"),
        (&reply_entry.id, "why?"),
    ] {
        let mut data = hub.store.entry(entry_id).unwrap().data;
        data["route"] = json!(route::admit(&[member_a.clone(), member_b.clone()], EntryKind::User, &data, "", false));
        hub.set_entry(entry_id, &data);
        assert_eq!(data["text"], text);
    }

    let base = |entry_id: Option<&str>| rooms::PendingAsk {
        member_id: "a".into(),
        member_gen: 0,
        round: 0,
        budget_id: 1,
        entry_id: entry_id.map(str::to_owned),
        after_seq: None,
        since: None,
        late: None,
        cited_seq: None,
        forced_steer: false,
        trigger_seq: 1,
    };

    assert_eq!(
        ask_priority(&hub, &base(Some(&mention_entry.id)), &member_a),
        crate::concurrency::Priority::P0Foreground
    );
    assert_eq!(
        ask_priority(&hub, &base(Some(&mention_entry.id)), &member_b),
        crate::concurrency::Priority::P1Interactive
    );
    assert_eq!(
        ask_priority(&hub, &base(Some(&broadcast_entry.id)), &member_a),
        crate::concurrency::Priority::P1Interactive
    );
    assert_eq!(ask_priority(&hub, &base(Some(&all_entry.id)), &member_a), crate::concurrency::Priority::P1Interactive);
    assert_eq!(
        ask_priority(&hub, &base(Some(&reply_entry.id)), &member_b),
        crate::concurrency::Priority::P1Interactive,
        "quoting a message does not make its author an explicit mention"
    );
    assert_eq!(
        ask_priority(&hub, &rooms::PendingAsk { forced_steer: true, ..base(Some(&broadcast_entry.id)) }, &member_a),
        crate::concurrency::Priority::P0Foreground
    );
    assert_eq!(
        ask_priority(&hub, &rooms::PendingAsk { round: 1, ..base(Some(&mention_entry.id)) }, &member_a),
        crate::concurrency::Priority::P1Interactive
    );
    assert_eq!(
        ask_priority(&hub, &rooms::PendingAsk { since: Some(1), ..base(Some(&mention_entry.id)) }, &member_a),
        crate::concurrency::Priority::P1Interactive
    );
    assert_eq!(
        ask_priority(&hub, &rooms::PendingAsk { late: Some(1), ..base(Some(&mention_entry.id)) }, &member_a),
        crate::concurrency::Priority::P1Interactive
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn speak_report_acquires_and_releases_governor_slot() {
    let room = Room::with(&["a", "b"]);
    let main = Lane::main(&room.group);
    let crew = crate::chat::work::FromGroup { id: room.group.clone(), name: "Crew".into() };

    let cap = room.hub.concurrency.status().auto_budget;
    let mut held = Vec::new();
    for _ in 0..cap {
        held.push(
            room.hub
                .concurrency
                .acquire(crate::concurrency::Priority::P0Foreground, crate::concurrency::WorkIsolation::ReadOnlyOrChat)
                .await,
        );
    }
    assert_eq!(room.hub.concurrency.status().active_count, cap);

    // speak::report must wait for a Governor slot before starting member `a`.
    let first = report("t1", "BLOCK hold_speak");
    persist_group_report(&room, "a", &first);
    speak::report(&room.hub, "a", &crew, first);
    room.until(|| room.hub.concurrency.status().waiting_count == 1, "speak waits for governor permit").await;
    assert!(!room.asked("a"), "member must not run while governor slots are saturated");

    // Free 1 slot -> member `a` starts and holds EXACTLY 1 permit (cap-1 held + 1 speak = cap, neither 0 nor 2).
    held.pop();
    room.until(|| room.hub.runtime(&room.thread("a")).status == BotStatus::Working, "a starts speak turn").await;
    let during = room.hub.concurrency.status();
    assert_eq!(during.active_count, cap, "speak turn must hold exactly 1 governor permit");
    assert_eq!(during.waiting_count, 0);

    // Finish member `a` -> speak permit releases cleanly (back to cap - 1).
    std::fs::write(room.dir.join("a/release"), "go").unwrap();
    room.until(|| room.replies(&main).len() == 1, "a completes speak reply").await;
    room.until(|| room.hub.concurrency.status().active_count == cap - 1, "speak permit released on completion").await;

    // Re-saturate and stop while speak waits: release its permit and persist the result only in this group.
    held.push(
        room.hub
            .concurrency
            .acquire(crate::concurrency::Priority::P0Foreground, crate::concurrency::WorkIsolation::ReadOnlyOrChat)
            .await,
    );
    let second = report("t2", "BLOCK hold_cancel");
    persist_group_report(&room, "a", &second);
    speak::report(&room.hub, "a", &crew, second);
    room.until(|| room.hub.concurrency.status().waiting_count == 1, "second speak waits for slot").await;
    stop(&room.hub, &room.group);
    let reported_in_group =
        || room.hub.store.messages_after(&main, 0, 100).unwrap().iter().any(|e| e.data["groupTask"]["task"] == "t2");
    room.until(reported_in_group, "group stop persists the waiting report in its group").await;
    assert_ne!(room.hub.runtime("a").status, BotStatus::Working, "no private fallback turn");
    assert!(room.hub.store.messages_after(&Lane::main("a"), 0, 100).unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(room.dir.join("a/prompts.jsonl")).unwrap().lines().count(), 1);
    room.until(|| room.hub.concurrency.status().waiting_count == 0, "waiting speak permit cancels cleanly").await;
    drop(held);
    assert_eq!(room.hub.concurrency.status().active_count, 0);
    room.shutdown().await;
}

#[tokio::test]
async fn explicit_mention_relay_reaches_three_members_and_returns_to_the_first() {
    let room = Room::with(&["a", "b", "c"]);
    let main = Lane::main(&room.group);
    room.send("@a CHAIN_PING", None).await;
    room.settle().await;
    let replies = room.replies(&main);
    let notices = room.notices(&main);
    let authors: Vec<_> = replies.iter().map(|(author, text)| (author.as_str(), text.as_str())).collect();
    assert_eq!(
        authors,
        [("a", "@b over to you"), ("b", "@c over to you"), ("c", "@a back to you"), ("a", "a done")],
        "a -> b -> c -> a explicit mentions all run, including the second visit to a: {notices:?} {replies:?}"
    );
    assert!(
        notices.is_empty(),
        "no limit notice on a legal relay: {notices:?} {authors:?} {replies:?} all={:?}",
        room.hub
            .store
            .messages_after(&main, 0, 100)
            .unwrap()
            .iter()
            .map(|e| (e.seq, e.kind.clone(), e.data.clone()))
            .collect::<Vec<_>>()
    );
    room.shutdown().await;
}

#[tokio::test]
async fn explicit_mention_relay_runs_with_group_rounds_off() {
    let room = Room::with(&["a", "b", "c"]);
    let main = Lane::main(&room.group);
    let mut cfg = room.hub.store.bot(&room.group).unwrap().unwrap().config;
    cfg.limits.set(LimitKey::GroupRounds, crate::store::Limit { on: false, at: 3 });
    room.hub.store.save_bot(&cfg).unwrap();
    room.send("@a CHAIN_PING", None).await;
    room.settle().await;
    let replies = room.replies(&main);
    let notices = room.notices(&main);
    let authors: Vec<_> = replies.iter().map(|(author, text)| (author.as_str(), text.as_str())).collect();
    assert_eq!(
        authors,
        [("a", "@b over to you"), ("b", "@c over to you"), ("c", "@a back to you"), ("a", "a done"),],
        "groupRounds off must not silently drop explicit mentions"
    );
    assert!(notices.is_empty(), "no limit notice when groupRounds is off: {notices:?}");
    room.shutdown().await;
}

#[tokio::test]
async fn report_explicit_mention_relays_to_c_and_back_to_a() {
    let room = Room::with(&["a", "b", "c"]);
    let main = Lane::main(&room.group);
    let crew = crate::chat::work::FromGroup { id: room.group.clone(), name: "Crew".into() };
    let first = report("t1", "Done. REPORT_RELAY_B");
    persist_group_report(&room, "a", &first);
    speak::report(&room.hub, "a", &crew, first);
    room.until(|| room.replies(&main).len() >= 4, "a -> b -> c -> a relay").await;
    room.settle().await;
    let said = room.replies(&main);
    let authors: Vec<_> = said.iter().map(|(author, text)| (author.as_str(), text.as_str())).collect();
    assert_eq!(
        authors,
        [("a", "@b relay-b"), ("b", "@c relay-c"), ("c", "@a relay-return"), ("a", "a done"),],
        "both A->B->C and A->B->A explicit mentions relay after a report: {:?}",
        room.notices(&main)
    );
    assert!(room.notices(&main).is_empty(), "legal relay must not defer anyone: {:?}", room.notices(&main));
    room.shutdown().await;
}

#[tokio::test]
async fn report_explicit_mention_round_trip_calls_a_again() {
    let room = Room::with(&["a", "b", "c"]);
    let main = Lane::main(&room.group);
    let crew = crate::chat::work::FromGroup { id: room.group.clone(), name: "Crew".into() };
    let first = report("t1", "Done. REPORT_RELAY_A");
    persist_group_report(&room, "a", &first);
    speak::report(&room.hub, "a", &crew, first);
    room.until(|| room.replies(&main).len() >= 3, "a -> b -> a round trip").await;
    room.settle().await;
    let said = room.replies(&main);
    let authors: Vec<_> = said.iter().map(|(author, text)| (author.as_str(), text.as_str())).collect();
    assert_eq!(
        authors,
        [("a", "@b relay-a"), ("b", "@a relay-a"), ("a", "a done")],
        "A->B->A second visit to a runs after a report: {:?}",
        room.notices(&main)
    );
    assert!(room.notices(&main).is_empty(), "legal round trip must not defer anyone: {:?}", room.notices(&main));
    room.shutdown().await;
}

#[tokio::test]
async fn report_explicit_mention_stopped_by_group_rounds_is_visible() {
    let room = Room::with(&["a", "b", "c"]);
    let main = Lane::main(&room.group);
    let mut cfg = room.hub.store.bot(&room.group).unwrap().unwrap().config;
    cfg.limits.set(LimitKey::GroupRounds, crate::store::Limit { on: true, at: 1 });
    room.hub.store.save_bot(&cfg).unwrap();
    let crew = crate::chat::work::FromGroup { id: room.group.clone(), name: "Crew".into() };
    let first = report("t1", "Done. SPEAK_NAME_B");
    persist_group_report(&room, "a", &first);
    speak::report(&room.hub, "a", &crew, first);
    room.until(|| !room.notices(&main).is_empty(), "groupRounds block notice").await;
    room.settle().await;
    let notices = room.notices(&main);
    assert!(
        notices.iter().any(|n| n.contains("@b") && n.contains("暂未调度") && n.contains("groupRounds limit reached")),
        "blocked explicit @ must produce a visible notice: {notices:?}"
    );
    let entries = room.hub.store.history(&main.chat, i64::MAX, 100).unwrap();
    assert!(
        entries.iter().any(|e| e.data["explicitMentionDeferred"] == true
            && e.data["targets"][0] == "b"
            && e.data["reason"] == "groupRounds limit reached"),
        "blocked explicit @ notice must carry target and reason: {entries:?}"
    );
    assert_eq!(room.replies(&main).len(), 1, "a spoke; blocked target did not start");
    room.shutdown().await;
}
