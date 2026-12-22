mod analysis;
mod bench;
mod brir;
mod ca;
mod camera;
mod convolver;
mod defaults;
mod diagnose;
mod head;
mod head_tracking;
mod log;
mod main_queue;
mod parallel;
mod pipeline;
mod selftest;
mod spectrum;
mod state;
mod surround_test;
mod ui;
mod vdsp;
mod virtual_device;
mod wav;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--selftest") {
        let ok = selftest::run(args.get(i + 1).map_or("", |s| s));
        std::process::exit(!ok as i32);
    }
    if let Some(i) = args.iter().position(|a| a == "--bench") {
        std::process::exit(!bench::run(args.get(i + 1).map_or("", |s| s), args.get(i + 2).map_or("", |s| s)) as i32);
    }
    if args.iter().any(|a| a == "--diagnose") {
        std::process::exit(!diagnose::run(&args) as i32);
    }
    ui::run();
}
