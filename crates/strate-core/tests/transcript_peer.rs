//! Peer messages in the console (#138), over the synthetic
//! `tests/fixtures/peer-home`. A message from another session reaches its
//! receiver as an `isMeta` user record of origin kind `peer`: the transcript
//! shows only its cross-session or teammate block, with its sender, and none
//! of the fixed text around it. A peer record with no block (a subagent's
//! hand-back, or one that only quotes the tag) and a meta record from anyone
//! else show nothing. Every db lives in a temp dir.

use strate_core::store::views::{self, TranscriptBody};

mod common;

use common::{Temp, batch, fixture_home};

/// The one session.
const P1: &str = "5e55c2c2-0000-4000-8000-0000000000f1";

#[test]
fn a_peer_message_shows_only_its_block_with_its_sender() {
    let t = Temp::new("transcript-peer");
    let (mut store, reader) = t.open();
    let path = fixture_home("peer-home").join(format!("projects/-work-peer/{P1}.jsonl"));
    store.ingest(&batch(&path)).expect("ingest");
    let agent: i64 = reader
        .query_row(
            "SELECT id FROM agents WHERE session_id = ?1 AND agent_id IS NULL",
            [P1],
            |r| r.get(0),
        )
        .expect("the session's orchestrator");
    let page = views::agent_transcript(&reader, agent, None).expect("transcript");
    let got: Vec<_> = page
        .entries
        .iter()
        .map(|e| match &e.body {
            TranscriptBody::User { text, sender } => (text.as_str(), sender.as_deref()),
            other => panic!("prompts only: {other:?}"),
        })
        .collect();
    assert_eq!(
        got,
        [
            ("Lorem ipsum dolor.", None),
            ("Dolor sit.", Some("ipsum-lead")),
            ("Amet elit.", Some("lorem-mate")),
            ("Lorem ipsum dolor.", None),
        ],
        "a tagged peer meta record gives its block alone; an untagged or quoting peer \
         record, a non-peer meta record and an untagged non-meta peer record give none"
    );
}
