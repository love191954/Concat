// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Writes one file's proxy and reports the time and copy it took.
//!
//! `cargo run -p concat-host --example proxy_bench -- <source> <target>`

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (source, target) = match args.as_slice() {
        [_, source, target] => (source.as_str(), std::path::Path::new(target)),
        _ => {
            eprintln!("usage: proxy_bench <source> <target>");
            std::process::exit(2);
        }
    };
    let info = concat_media::probe(source).expect("probes source");
    let video = info.video.expect("has video");
    let size = concat_host::proxy::size_for(video.width, video.height);
    let started = std::time::Instant::now();
    concat_host::proxy::write(source, target, size, None).expect("writes proxy");
    let elapsed = started.elapsed();
    let info = concat_media::probe(target).expect("probes proxy");
    let out = info.video.expect("proxy has video");
    let frames = out.frame_rate.fps().as_f64();
    println!(
        "source={}x{} proxy={}x{} frames={} keyframes={} duration={:.3}s build={:.2}s bytes={}",
        video.width,
        video.height,
        out.width,
        out.height,
        (info.duration.map(|d| d.as_f64()).unwrap_or(0.0) * frames).round() as u64,
        out.keyframes.len(),
        info.duration.map(|d| d.as_f64()).unwrap_or(0.0),
        elapsed.as_secs_f64(),
        std::fs::metadata(target).map(|m| m.len()).unwrap_or(0),
    );
}
