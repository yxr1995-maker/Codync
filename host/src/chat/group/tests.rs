use super::*;
use serde_json::json;

fn bot(id: &str, name: &str) -> BotConfig {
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

#[test]
fn mentions_pick_responders_and_no_mention_means_everyone() {
    let members = [bot("a", "Alice Chen"), bot("b", "Bob"), bot("c", "尼采課")];
    let ids = |m: &[BotConfig], text: &str| -> Vec<String> {
        responders(m, &[said(text)]).into_iter().map(|b| b.id.clone()).collect()
    };
    assert_eq!(ids(&members, "hi all"), ["a", "b", "c"]);
    assert_eq!(ids(&members, "@bob can you look"), ["b"]);
    assert_eq!(ids(&members, "@alicechen and @Alice"), ["a"]);
    assert_eq!(ids(&members, "@尼采課幫我整理"), ["c"], "CJK names can run into the message");
    assert_eq!(ids(&members, "@bobby?"), ["a", "b", "c"], "a longer word isn't a mention");
    assert_eq!(ids(&members, "@all go"), ["a", "b", "c"]);
    let mut reply = said("why?");
    reply.data["replyTo"] = json!({"id": "x", "author": "b", "text": "done"});
    let replied: Vec<String> = responders(&members, &[reply]).into_iter().map(|b| b.id.clone()).collect();
    assert_eq!(replied, ["b"], "a reply asks the bot it quotes");
}

#[test]
fn later_rounds_ask_only_the_members_another_member_mentioned() {
    let members = [bot("a", "Alice"), bot("b", "Bob"), bot("c", "Cara")];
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
        let first = speakers(&members, &[said("@cara look")], Some(late), 0, &HashMap::new());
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
        let hub = Hub::new(
            store,
            "test-host".into(),
            crate::remote::identity::Identity::load_or_create(&dir).unwrap(),
            "test-token".into(),
            19222,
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
        serde_json::from_value::<serde_json::Value>(sent["entry"].clone())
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
                let ids = ["a", "b"].map(|b| [b.to_owned(), self.thread(b)]);
                let idle = ids.iter().flatten().all(|b| self.hub.runtime(b).status == BotStatus::Idle);
                if idle && self.hub.bots_json(0).unwrap().iter().all(|b| b["status"] == "idle") {
                    break;
                }
            }
        })
        .await
        .expect("room settles");
    }

    /// `member`'s reply thread in the group.
    fn thread(&self, member: &str) -> String {
        thread::id(&self.group, member)
    }

    async fn shutdown(self) {
        self.hub.shutdown().await;
        let _ = std::fs::remove_dir_all(self.dir);
    }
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
    // `a` answers the user; `b` then sees a bot spoke last and passes. Nobody named anyone: no second round.
    assert_eq!(room.replies(&main), [("a".to_owned(), "reply: group".to_owned())]);
    let prompts = |bot: &str| std::fs::read_to_string(room.dir.join(bot).join("prompts.jsonl")).unwrap_or_default();
    assert_eq!((prompts("a").lines().count(), prompts("b").lines().count()), (1, 1));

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
    assert!(prompts("b").lines().last().unwrap().contains(r"a: @b over to you"), "b is asked in round two");
    assert_eq!(prompts("b").lines().count(), 3);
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

    room.send("/pdf merge these", None).await;
    room.settle().await;
    let prompts = |id: &str| std::fs::read_to_string(room.dir.join(id).join("prompts.jsonl")).unwrap();
    assert!(prompts("a").contains(r#"User: [Codync: the user picked the \"PDF\" skill"#), "{}", prompts("a"));
    assert!(
        prompts("b").contains("User: /pdf merge these"),
        "a member without it reads what was typed: {}",
        prompts("b")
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
    assert!(
        prompts("a").contains(r#"User: [Codync: this replies to your message: \"reply: group\"] @a about that"#),
        "the room line carries the quote: {}",
        prompts("a")
    );
    let send = |b: serde_json::Value| crate::api::dispatch(&room.hub, &Caller::Local, "send", b);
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
        prompts("b")
            .lines()
            .last()
            .unwrap()
            .contains(r#"[Codync: this replies to the user's earlier message: \"main\"]\naside"#),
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

/// `a` answers the room from its reply thread there: its own chat's turn doesn't hold the room up.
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
    // Its reply thread isn't the box's: it takes no seat under maxThreads and the dispatcher leaves it alone.
    let thread = room.thread("a");
    assert!(room.hub.store.bot(&thread).unwrap().is_some_and(|r| r.config.is_room()));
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

/// One reply thread per member and group, whose session goes on across room turns until it took `MAX_TURNS`; it goes
/// when the member leaves, and a new one answers when it comes back.
#[tokio::test]
async fn a_reply_thread_keeps_its_session_and_goes_with_the_member() {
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
    assert!(prompt.contains("User: @a second") && !prompt.contains("@a first"), "only what's new: {prompt}");
    // What the user said in the room reaches the member's dreaming as the user's words.
    let read = room.hub.store.conversation_since("a", std::slice::from_ref(&room.group), 0, 100).unwrap();
    assert!(read.iter().any(|e| e.data["text"] == "@a second"));

    // A session that took its room turns starts over, and reads the room's recent lines again.
    room.hub.store.kv_set(&thread::turns_key(&thread), &thread::MAX_TURNS.to_string()).unwrap();
    let prompt = ask("@a third").await;
    assert_eq!(begun(), 2, "a new session");
    assert!(prompt.contains("@a first"), "a new session reads the room: {prompt}");

    room.hub.update_bot(&json!({"id": room.group, "members": ["b"]})).unwrap();
    assert!(row().is_none(), "it left with the member");
    // Back in the group, the member answers from a new reply thread, which keeps its session in turn.
    room.hub.update_bot(&json!({"id": room.group, "members": ["a", "b"]})).unwrap();
    ask("@a fourth").await;
    assert_eq!(begun(), 3, "a new thread, a new session");
    let prompt = ask("@a fifth").await;
    assert_eq!(begun(), 3, "the new thread keeps its session");
    assert!(!prompt.contains("@a fourth"), "only what's new: {prompt}");
    assert!(row().is_some_and(|r| r.config.is_room() && r.session_id.is_some()));

    // The group's deletion takes its reply threads with it.
    room.hub.delete_bot(&room.group).unwrap();
    assert!(row().is_none() && room.hub.store.kv_get(&thread::turns_key(&thread)).is_none());
    room.shutdown().await;
}

/// A card in a group waits on the reply thread of the member that raised it; a thread's on that thread.
#[test]
fn a_card_in_a_group_is_answered_by_its_members_reply_thread() {
    let card = |author: &str, thread: Option<&str>| Entry {
        bot_id: "g".into(),
        kind: "permission".into(),
        data: json!({"author": author, "thread": thread.map(|id| json!({"id": id}))}),
        ..said("")
    };
    assert_eq!(crate::chat::work::card_actor(&card("a", None)), thread::id("g", "a"));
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
    assert!(prompts.contains("a: @b over to you"), "b sees what named it: {prompts}");
    assert_eq!(room.replies(&main), [("a".to_owned(), "@b over to you".to_owned())]);
    room.shutdown().await;
}

#[test]
fn pass_is_recognized_loosely() {
    for t in ["(pass)", " (pass) ", "\"(pass)\"", "pass.", ""] {
        assert!(is_pass(t), "{t:?}");
    }
    assert!(!is_pass("I'll pass this to Bob"));
}

#[test]
fn a_routine_that_ends_in_a_pass_says_nothing() {
    for t in [
        "(pass)",
        "Product newsletter, doesn't qualify. (pass)",
        "**Nothing new in the inbox.**\n\n(pass)",
        "All quiet.\n  (pass)  \n",
        "Shipped.\n(pass).",
        "**(pass)**",
        "產品電子報，不符合條件。(pass)",
        "沒有新郵件。(pass)。",
        "",
    ] {
        assert!(ends_in_pass(t), "{t:?}");
    }
    for t in [
        "I'll pass this to Bob",
        "Nothing to pass.",
        "Something to report.",
        "Build failed.\n***",
        "The (pass) line was empty.\nso nothing ran",
        "Nightly checks:\n- build (fail)\n- lint (pass)",
        "- (pass)",
        "條件(pass)",
    ] {
        assert!(!ends_in_pass(t), "{t:?}");
    }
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
            "assistant@cloud".into(),
            "missing-local".into(),
        ],
    )
    .unwrap();
    assert_eq!(kept, ["local", "reviewer@desk", "tester@server.work"]);

    let err = valid_members(&store, "new-group", &["other-group".into()]).unwrap_err().to_string();
    assert!(err.contains("group can't be a member"), "{err}");
    let err = valid_members(&store, "new-group", &["assistant@cloud".into()]).unwrap_err().to_string();
    assert!(err.contains("at least one bot"), "{err}");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn remote_mentions_disambiguate_same_name_across_computers() {
    let members = [
        bot("a", "Alice"),
        bot("chief@oracle-sj-node", "Chief"),
        bot("chief@macbook-pro", "Chief"),
        bot("tester@server.work", "QA Bot"),
    ];
    let ids =
        |text: &str| -> Vec<String> { responders(&members, &[said(text)]).into_iter().map(|b| b.id.clone()).collect() };
    assert_eq!(ids("@chief@oracle-sj-node please check"), ["chief@oracle-sj-node"]);
    assert_eq!(ids("@Chief@macbook-pro over to you"), ["chief@macbook-pro"]);
    assert_eq!(ids("@chief please check"), ["chief@oracle-sj-node", "chief@macbook-pro"]);
    assert_eq!(ids("@tester@server check"), ["tester@server.work"]);
    assert_eq!(ids("@qa@server check"), ["tester@server.work"]);
}

#[tokio::test]
async fn group_with_remote_members_deduplicates_case_insensitively_and_reports_runtime() {
    let room = Room::with(&["a"]);
    let group_id = room
        .hub
        .create_bot(
            serde_json::from_value(json!({
                "id": "",
                "kind": "group",
                "name": "Cross",
                "members": ["a", "reviewer@desk"]
            }))
            .unwrap(),
        )
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let again = room
        .hub
        .create_bot(
            serde_json::from_value(json!({
                "id": "",
                "kind": "group",
                "name": "Cross Dup",
                "members": ["Reviewer@Desk", "a"]
            }))
            .unwrap(),
        )
        .unwrap();
    assert_eq!(again["id"], group_id);
    assert_eq!(room.hub.bot_name("reviewer@desk"), "reviewer@desk");

    let cfg = room.hub.store.bot(&group_id).unwrap().unwrap().config;
    let turn = room.hub.groups.start(&Lane::main(&group_id));
    room.hub.groups.set_remote(&group_id, turn.epoch, "reviewer@desk", "Running on desk…");
    let runtime = room.hub.group_runtime(&cfg);
    assert_eq!(runtime.status, BotStatus::Working);
    assert_eq!(runtime.activity, "reviewer@desk: Running on desk…");
    room.hub.groups.clear_remote(&group_id, turn.epoch, "reviewer@desk");
    assert_eq!(room.hub.group_runtime(&cfg).status, BotStatus::Idle);
    assert!(room.hub.groups.ended(&Lane::main(&group_id), turn.epoch).is_none());

    room.shutdown().await;
}

#[test]
fn bot_initiated_trigger_excludes_sender_and_matches_structured_mentions() {
    let members = [bot("a", "Alice"), bot("b", "Bob"), bot("reviewer@desk", "Reviewer")];
    let agent_msg = |author: &str, text: &str, mentions: Option<serde_json::Value>| Entry {
        seq: 10,
        kind: "agent".into(),
        data: match mentions {
            Some(m) => json!({"text": text, "author": author, "mentions": m}),
            None => json!({"text": text, "author": author}),
        },
        ..said(text)
    };
    let ids =
        |entry: Entry| -> Vec<String> { responders(&members, &[entry]).into_iter().map(|b| b.id.clone()).collect() };

    assert_eq!(ids(agent_msg("a", "hello", None)), ["b", "reviewer@desk"]);
    assert_eq!(ids(agent_msg("a", "please check", Some(json!(["reviewer@desk"])))), ["reviewer@desk"]);
    assert_eq!(ids(agent_msg("a", "hello @a", None)), ["b", "reviewer@desk"], "never wakes sender itself");
    assert_eq!(ids(agent_msg("a", "heads up", Some(json!(["all"])))), ["b", "reviewer@desk"]);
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
    assert!(!a_prompts.contains("[Group chat"), "sender should not reply to itself: {a_prompts}");

    // Target `b` saw `a: TRIGGER_REPLY please inspect` (not `User:`) and never saw `a`'s private DM.
    let b_prompts = std::fs::read_to_string(room.dir.join("b/prompts.jsonl")).unwrap();
    assert!(b_prompts.contains("a: TRIGGER_REPLY please inspect"), "{b_prompts}");
    assert!(!b_prompts.contains("User: TRIGGER_REPLY"), "{b_prompts}");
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
    let make = |projects: serde_json::Value| {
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

    let t_bound_a = thread::id(&bound_id, "a");
    let t_unbound_a = room.thread("a");
    send_to(&bound_id, "@a hello workspace").await.unwrap();
    settle_threads(&room.hub, &[t_bound_a.clone(), t_unbound_a.clone()]).await;

    let bound_cfg = room.hub.store.bot(&t_bound_a).unwrap().unwrap().config;
    assert_eq!(bound_cfg.cwd, ws1.to_string_lossy());
    assert!(bound_cfg.projects.is_empty());

    let ws1_sessions = std::fs::read_to_string(ws1.join("sessions.jsonl")).unwrap();
    let ws1_session_req: serde_json::Value = serde_json::from_str(ws1_sessions.lines().last().unwrap()).unwrap();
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
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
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
    let ws2_session_req: serde_json::Value = serde_json::from_str(ws2_sessions.lines().last().unwrap()).unwrap();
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
