//! Scan the real ~/.claude and ~/.codex history; prints counts and timings only.
use std::time::Instant;

fn main() {
    let t = Instant::now();
    let projects = agentdeck_store::discover_projects();
    println!("discover_projects: {} folders in {:?}", projects.len(), t.elapsed());

    let t = Instant::now();
    let mut n = 0;
    let (mut cl, mut cx) = (0, 0);
    let mut samples = Vec::new();
    for p in &projects {
        for c in agentdeck_store::list_conversations(p).unwrap() {
            n += 1;
            match c.agent {
                agentdeck_core::AgentKind::Claude => cl += 1,
                agentdeck_core::AgentKind::Codex => cx += 1,
            }
            if samples.len() < 3 {
                samples.push((c.agent, c.title.clone()));
            }
        }
    }
    println!(
        "list_conversations over all projects (cache warm): {n} (claude {cl}, codex {cx}) in {:?}",
        t.elapsed()
    );
    for (a, t) in samples {
        println!("sample [{a}] {t}");
    }
    let t = Instant::now();
    if let Some(p) = projects.first()
        && let Some(c) = agentdeck_store::list_conversations(p).unwrap().first() {
            let tr = agentdeck_store::load_transcript(c).unwrap();
            println!("load_transcript: {} entries in {:?}", tr.len(), t.elapsed());
        }
}
