//! Development probe: checks pattern formatting and per-channel sync.
use traqueur::mpt::Module;

fn main() {
    let path = std::env::args().nth(1).expect("path");
    let data = std::fs::read(&path).unwrap();
    let t = std::time::Instant::now();
    let mut main = Module::load(&data, &[]).unwrap();
    println!("load main: {:?}", t.elapsed());
    let n = main.num_channels();
    println!("lib {} ext {:?}", traqueur::mpt::library_version(), &traqueur::mpt::supported_extensions()[..8]);
    println!(
        "title={:?} type={} ch={} orders={} patterns={} ins={} smp={} dur={:.1}",
        main.metadata("title"), main.metadata("type"), n, main.num_orders(), main.num_patterns(),
        main.num_instruments(), main.num_samples(), main.duration()
    );
    let pat = main.order_pattern(0);
    for row in 0..4 {
        let mut line = String::new();
        let mut hl = String::new();
        for ch in 0..n.min(4) {
            let (t, h) = main.format_cell(pat, row, ch);
            line += &format!("[{t}]");
            hl += &format!("[{h}]");
        }
        println!("{line}\n{hl}");
    }
    let t = std::time::Instant::now();
    let mut voices: Vec<Module> = (0..n)
        .map(|c| {
            let mut m = Module::load(&data, &[]).unwrap();
            for other in 0..n {
                if std::env::var("VOL").is_ok() {
                    if other != c { m.set_channel_volume(other, 0.0); }
                } else {
                    if other != c { m.set_channel_mute(other, true); }
                }
            }
            m
        })
        .collect();
    println!("load {} voices: {:?}", n, t.elapsed());
    let t = std::time::Instant::now();
    let info = Module::load(&data, &[("load.skip_samples", "1")]).unwrap();
    println!("load info (skip samples): {:?} rows={}", t.elapsed(), info.pattern_num_rows(pat));

    let rate = 48000;
    let block = 256;
    let mut l = vec![0f32; block];
    let mut r = vec![0f32; block];
    let mut mono = vec![0f32; block];
    let mut sum = vec![0f32; block];
    let (mut tm, mut tv) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
    let mut worst = 0f32;
    let mut peak = 0f32;
    let seconds = 40;
    for i in 0..(rate as usize * seconds / block) {
        if i == 2000 {
            main.set_position_seconds(70.0);
            for v in &mut voices { v.set_position_seconds(70.0); }
        }
        let t = std::time::Instant::now();
        let got = main.read_stereo(rate, &mut l, &mut r);
        tm += t.elapsed();
        if got == 0 { break; }
        sum.fill(0.0);
        let t = std::time::Instant::now();
        for (c, v) in voices.iter_mut().enumerate() {
            if std::env::var("VOL").is_ok() {
                for other in 0..n { if other != c as i32 { v.set_channel_volume(other, 0.0); } }
            }
            v.read_mono(rate, &mut mono);
            for (s, m) in sum.iter_mut().zip(&mono) { *s += m; }
        }
        tv += t.elapsed();
        for k in 0..block {
            let m = (l[k] + r[k]) * 0.5;
            peak = peak.max(m.abs());
            worst = worst.max((m - sum[k]).abs());
        }
        if voices.iter().any(|v| v.current_row() != main.current_row() || v.current_order() != main.current_order()) {
            println!("DESYNC at block {i}");
            break;
        }
    }
    println!("main render {:?}, voices render {:?} for {seconds}s audio; peak {peak:.3}, worst sum error {worst:.4}", tm, tv);
}
