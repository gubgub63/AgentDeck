//! Print AgentDeck's saved conversations. CLI history is not imported.
use std::time::Instant;

fn main() {
    let t = Instant::now();
    let store = agentdeck_store::Store::open_default().expect("open AgentDeck store");
    let projects = store.projects();
    println!("saved projects: {} in {:?}", projects.len(), t.elapsed());

    let t = Instant::now();
    let mut n = 0;
    let (mut cl, mut cx) = (0, 0);
    let mut samples = Vec::new();
    for p in projects {
        for c in store.conversations_for(&p.path) {
            n += 1;
            match c.agent {
                agentdeck_core::AgentKind::Claude => cl += 1,
                agentdeck_core::AgentKind::Codex => cx += 1,
                _ => {}
            }
            if samples.len() < 3 {
                samples.push((c.agent, c.title.clone()));
            }
        }
    }
    println!(
        "app conversations over all projects: {n} (claude {cl}, codex {cx}) in {:?}",
        t.elapsed()
    );
    for (a, t) in samples {
        println!("sample [{a}] {t}");
    }
}
