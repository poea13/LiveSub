#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod asr_models;
mod desktop;
mod media;
mod models;
mod online_subs;
mod server;
mod smb;
mod worker;

use std::env;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use sub_sync::{
    spawn_udp_beacon_responder, JobStage, SUBNODE_DISCOVERY_PORT, SUBNODE_HTTP_PORT,
};
use worker::{JobRequest, NodeState, WorkerHandle};

fn make_node_name() -> String {
    env::var("COMPUTERNAME")
        .or_else(|_| env::var("HOSTNAME"))
        .unwrap_or_else(|_| "LiveSub-PC".to_string())
}

fn make_node_id(name: &str) -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("pc-{}-{:x}", name.to_ascii_lowercase(), ts & 0xFFFF_FFFF)
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut http_port = SUBNODE_HTTP_PORT;
    let mut udp_port = SUBNODE_DISCOVERY_PORT;
    let mut cli_file: Option<PathBuf> = None;
    let mut cli_target_lang = "zh".to_string();
    let mut cli_bilingual = true;
    let mut cli_also_en = false;
    let mut headless = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--port" if i + 1 < args.len() => {
                http_port = args[i + 1].parse().unwrap_or(SUBNODE_HTTP_PORT);
                i += 2;
            }
            "--udp-port" if i + 1 < args.len() => {
                udp_port = args[i + 1].parse().unwrap_or(SUBNODE_DISCOVERY_PORT);
                i += 2;
            }
            "--file" if i + 1 < args.len() => {
                cli_file = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--target-lang" if i + 1 < args.len() => {
                cli_target_lang = args[i + 1].clone();
                i += 2;
            }
            "--mono" | "--no-bilingual" => {
                cli_bilingual = false;
                i += 1;
            }
            "--also-en" => {
                cli_also_en = true;
                i += 1;
            }
            "--headless" | "--no-ui" => {
                headless = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    // Single-instance desktop guard: if already running, bring up the UI window and exit.
    if !headless && cli_file.is_none() && desktop::is_existing_instance_alive(http_port) {
        desktop::launch_app_window(http_port);
        return;
    }

    let node_name = make_node_name();
    let node_id = make_node_id(&node_name);
    let state = Arc::new(Mutex::new(NodeState::new(node_id, node_name.clone(), http_port)));
    let worker = WorkerHandle::start(state.clone());

    if let Some(path) = cli_file {
        let job_id = worker.submit(JobRequest::FromLocalPath {
            path,
            target_lang: cli_target_lang,
            bilingual: cli_bilingual,
            also_translate_en: cli_also_en,
            write_sidecar: true,
        });
        loop {
            thread::sleep(Duration::from_millis(400));
            let Some(info) = state.lock().unwrap().get_job(&job_id) else {
                break;
            };
            println!(
                "  [{:?}] {:>3}% ({:.1}s) {}",
                info.stage,
                info.progress,
                info.elapsed_ms as f32 / 1000.0,
                info.detail
            );
            if matches!(info.stage, JobStage::Done | JobStage::Failed) {
                if let Some(side) = info.sidecar_path {
                    println!("[OK] 输出文件: {}", side);
                }
                if info.stage == JobStage::Failed {
                    std::process::exit(1);
                }
                break;
            }
        }
        return;
    }

    let beacon = state.lock().unwrap().beacon();
    let lan_hint = beacon
        .lan_ips
        .first()
        .map(|ip| format!("http://{}:{}", ip, http_port))
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", http_port));

    let stop = Arc::new(AtomicBool::new(false));
    let beacon_state = state.clone();
    let _udp_handle = spawn_udp_beacon_responder(
        Arc::new(move || beacon_state.lock().unwrap().beacon()),
        udp_port,
        stop.clone(),
    )
    .ok();

    if headless {
        if let Err(e) = server::run_http_server(http_port, worker) {
            eprintln!("[FATAL] HTTP 服务异常: {}", e);
            stop.store(true, Ordering::Relaxed);
            std::process::exit(1);
        }
        stop.store(true, Ordering::Relaxed);
        return;
    }

    // Desktop GUI mode: run HTTP server in background, mount system tray, open standalone app window.
    let server_stop = stop.clone();
    let http_handle = thread::Builder::new()
        .name("subnode-http-accept".to_string())
        .spawn(move || {
            if let Err(e) = server::run_http_server(http_port, worker) {
                eprintln!("[FATAL] HTTP 服务异常: {}", e);
            }
            server_stop.store(true, Ordering::Relaxed);
        })
        .expect("spawn http server");

    for _ in 0..15 {
        if desktop::is_existing_instance_alive(http_port) {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    let tray_stop = stop.clone();
    desktop::spawn_tray_icon(
        http_port,
        lan_hint,
        Arc::new(move || {
            tray_stop.store(true, Ordering::Relaxed);
            desktop::remove_tray_icon();
            std::process::exit(0);
        }),
    );

    desktop::launch_app_window(http_port);

    let _ = http_handle.join();
    desktop::remove_tray_icon();
    stop.store(true, Ordering::Relaxed);
}
