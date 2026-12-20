//! Development probe: plays a module headlessly and reports engine health.
use std::time::Duration;
use traqueur::audio::{Command, Engine, RenderSettings};

fn main() {
    let path = std::env::args().nth(1).expect("path");
    let seconds: u64 = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(4);
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    let engine = Engine::new(tx);
    engine.shared.set_volume(if std::env::var("AUDIBLE").is_ok() { 0.5 } else { 0.0 });
    let loaded = traqueur::track::load(std::path::Path::new(&path), 1, true).unwrap();
    println!("{} [{}] {} ch, voiced {:?}", loaded.info.display_title(), loaded.info.format, loaded.info.channels,
        loaded.info.voiced.iter().filter(|v| **v).count());
    engine.send(Command::SetSettings(RenderSettings::default()));
    engine.send(Command::Load { track: loaded.track, flush: true, play: true });
    let start = std::time::Instant::now();
    let mut last_row = -1;
    let mut rows = 0;
    let mut seeked = false;
    while start.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_millis(8));
        while let Ok(event) = rx.try_recv() { println!("event: {event:?}"); }
        let playhead = engine.shared.playhead();
        let mut latest = None;
        {
            let mut timeline = engine.shared.timeline.lock();
            while timeline.front().is_some_and(|s| s.frame <= playhead) { latest = timeline.pop_front(); }
        }
        if let Some(s) = latest {
            if s.row != last_row { rows += 1; last_row = s.row;
                if rows % 16 == 1 { println!("t={:.2}s playhead={} ord {} pat {} row {} bpm {:.0} ch {} load {:.2}%", start.elapsed().as_secs_f32(), playhead, s.order, s.pattern, s.row, s.bpm, s.playing_channels, engine.shared.load()*100.0); }
            }
        }
        if !seeked && start.elapsed() > Duration::from_secs(seconds / 2) {
            seeked = true;
            engine.send(Command::SeekSeconds(60.0));
            println!("-- seek to 60s");
        }
    }
    let mut window = vec![0f32; 8];
    let scopes = engine.shared.scopes.lock();
    scopes.read_master(0, engine.shared.playhead(), &mut window);
    println!("underruns {} latency {:.1}ms rate {} scope end {} sample {:?}", engine.shared.underruns.load(std::sync::atomic::Ordering::Relaxed), engine.shared.latency_seconds()*1000.0, engine.shared.rate(), scopes.end, &window[..3]);
}
