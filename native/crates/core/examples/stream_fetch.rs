//! Measurement tool: `stream_fetch <tools folder> <link> <out folder> [start] [end]`.

use std::path::PathBuf;
use std::time::Instant;

use borncut_core::CancelFlag;
use borncut_core::stream::{Request, Tools, fetch, http_fetcher, lookup, parse_link, parse_time};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let tools = PathBuf::from(&args[0]);
    let tools = Tools {
        ytdlp: tools.join("yt-dlp.exe"),
        qjs: tools.join("qjs.exe"),
        ffmpeg: tools.join("ffmpeg.exe"),
    };
    let link = parse_link(&args[1]).expect("link");
    let cancel = CancelFlag::new();
    let started = Instant::now();
    let info = lookup(&tools, &link.id, &cancel).expect("lookup");
    println!(
        "lookup {:.1}s: {} s, video {} audio {:?}",
        started.elapsed().as_secs_f64(),
        info.duration,
        info.video.id,
        info.audio.as_ref().map(|a| &a.id)
    );
    let start = args.get(3).and_then(|t| parse_time(t)).unwrap_or(0.0);
    let end = args
        .get(4)
        .and_then(|t| parse_time(t))
        .unwrap_or(info.duration);
    println!("estimate {} bytes", info.estimate_bytes(start, end));
    let request = Request {
        tools,
        info,
        start,
        end,
        dir: PathBuf::from(&args[2]),
    };
    let started = Instant::now();
    let mut joining = None;
    let fetched = fetch(&request, &http_fetcher(), &cancel, |percent| {
        if percent.is_none() {
            joining.get_or_insert(started.elapsed().as_secs_f64());
        }
    })
    .unwrap_or_else(|error| panic!("{error:?}"));
    let size = std::fs::metadata(&fetched.path).map_or(0, |m| m.len());
    println!(
        "fetch {:.1}s (join from {:?}), {} bytes, reused {}\n{}",
        started.elapsed().as_secs_f64(),
        joining,
        size,
        fetched.reused,
        fetched.path.display()
    );
}
