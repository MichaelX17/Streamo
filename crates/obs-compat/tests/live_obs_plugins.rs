// SPDX-License-Identifier: GPL-3.0-only
//! End-to-end integration tests for `streamo-obs-host` against real system `libobs`,
//! `TalkTure` (`talkture.so`), and OBS `obs-filters.so` (`gs_effect` video + audio filters).

use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use streamo_obs_compat::{ObsHostClient, ObsItemKind, ObsPropertyType};

/// Write a tiny valid 24-bit BMP image filled with a solid `(r, g, b)` color.
/// FFmpeg / `gs_image_file_ex_init` decodes BMP natively with zero external crates.
fn write_solid_bmp(path: &Path, width: u32, height: u32, r: u8, g: u8, b: u8) {
    let row_stride = (width * 3).div_ceil(4) * 4;
    let pixel_bytes = row_stride * height;
    let file_size = 54 + pixel_bytes;
    let mut buf = Vec::with_capacity(file_size as usize);
    // BITMAPFILEHEADER (14 bytes)
    buf.extend_from_slice(b"BM");
    buf.extend_from_slice(&file_size.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&54u32.to_le_bytes());
    // BITMAPINFOHEADER (40 bytes)
    buf.extend_from_slice(&40u32.to_le_bytes());
    buf.extend_from_slice(&(width as i32).to_le_bytes());
    buf.extend_from_slice(&(height as i32).to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&24u16.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&pixel_bytes.to_le_bytes());
    buf.extend_from_slice(&2835i32.to_le_bytes());
    buf.extend_from_slice(&2835i32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    // Pixels (BGR bottom-up)
    for _ in 0..height {
        for _ in 0..width {
            buf.push(b);
            buf.push(g);
            buf.push(r);
        }
        buf.extend(std::iter::repeat_n(0u8, (row_stride - width * 3) as usize));
    }
    std::fs::write(path, &buf).expect("write bmp");
}

fn find_talkture() -> Option<(PathBuf, PathBuf)> {
    let home = std::env::var("HOME").ok()?;
    let base = PathBuf::from(home).join(".config/obs-studio/plugins/talkture");
    let bin = base.join("bin/64bit/talkture.so");
    let data = base.join("data");
    if bin.is_file() && data.is_dir() {
        Some((bin, data))
    } else {
        None
    }
}

fn find_obs_filters() -> Option<(PathBuf, PathBuf)> {
    for (bin, data) in [
        (
            "/usr/lib/obs-modules/core/obs-filters.so",
            "/usr/share/obs/obs-modules/core/obs-filters",
        ),
        (
            "/usr/lib/obs-plugins/obs-filters.so",
            "/usr/share/obs/obs-plugins/obs-filters",
        ),
    ] {
        let b = PathBuf::from(bin);
        let d = PathBuf::from(data);
        if b.is_file() && d.is_dir() {
            return Some((b, d));
        }
    }
    None
}

fn make_sine_stereo(sample_rate: u32, frames: usize, amp: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = (i as f32) / (sample_rate as f32);
        let v = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * amp;
        out.push(v);
        out.push(v);
    }
    out
}

#[test]
fn live_talkture_and_obs_filters_end_to_end() {
    let host_bin = PathBuf::from(env!("CARGO_BIN_EXE_streamo-obs-host"));
    let tmp = std::env::temp_dir().join(format!("streamo-obs-e2e-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let client = ObsHostClient::with_binary(host_bin, tmp.join("shm"), tmp.join("cfg"));

    let Ok((version, gfx_ready, _fe_ready)) = client.ensure_started() else {
        eprintln!("Skipping live libobs test: system libobs not available");
        return;
    };
    eprintln!("streamo-obs-host connected: libobs={version} graphics_ready={gfx_ready}");

    // 1. Validate TalkTure end-to-end if installed on this machine
    if let Some((tt_bin, tt_data)) = find_talkture() {
        client.sync_audio_sources(vec!["Streamo Mic".into(), "System Audio".into()]).unwrap();
        let res = client.load_plugin("talkture", &tt_bin, &tt_data).unwrap();
        assert!(res.loaded, "TalkTure failed to load: {:?}", res.error);
        assert!(
            res.registered_items
                .iter()
                .any(|i| i.id == "talkture_source" && i.kind == ObsItemKind::InputSource),
            "talkture_source not registered: {:?}",
            res.registered_items
        );

        let (props, defaults) = client.get_properties(None, "talkture_source", json!({})).unwrap();
        let audio_prop = props
            .iter()
            .find(|p| p.name == "audio_source" && p.kind == ObsPropertyType::List)
            .expect("TalkTure audio_source list property missing");
        assert!(
            audio_prop.list_items.iter().any(|item| item.value == json!("Streamo Mic")),
            "Streamo Mic not visible to TalkTure obs_enum_sources: {:?}",
            audio_prop.list_items
        );
        eprintln!("TalkTure properties verified ({} props, defaults={defaults})", props.len());

        if gfx_ready {
            let img_silent = tmp.join("silent.bmp");
            let img_quiet = tmp.join("quiet.bmp");
            let img_loud = tmp.join("loud.bmp");
            write_solid_bmp(&img_silent, 32, 32, 240, 20, 20); // Red = Silent
            write_solid_bmp(&img_quiet, 32, 32, 20, 240, 20); // Green = Quiet
            write_solid_bmp(&img_loud, 32, 32, 20, 20, 240); // Blue = Loud

            let settings = json!({
                "audio_source": "Streamo Mic",
                "img_silent": img_silent.to_string_lossy(),
                "img_quiet": img_quiet.to_string_lossy(),
                "img_loud": img_loud.to_string_lossy(),
                "quiet_db": -40.0,
                "loud_db": -18.0,
                "hold_ms": 50,
                "blink_interval_ms": 0,
                "render_width": 32,
                "render_height": 32,
            });
            let inst = client.create_source("talkture_source", "TalkTure Test", settings).unwrap();

            // Wait for initial Silent frame (Red: B<60, G<60, R>180)
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut silent_ok = false;
            while Instant::now() < deadline {
                if let Some(frame) = client.poll_source_frame(inst) {
                    assert_eq!((frame.width, frame.height), (32, 32));
                    let center = (16 * 32 + 16) * 4;
                    let (b, g, r, a) = (
                        frame.bgra[center],
                        frame.bgra[center + 1],
                        frame.bgra[center + 2],
                        frame.bgra[center + 3],
                    );
                    if r > 180 && g < 80 && b < 80 && a > 200 {
                        silent_ok = true;
                        eprintln!("TalkTure Silent frame verified: BGRA=({b},{g},{r},{a})");
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(silent_ok, "TalkTure did not render Silent (red) frame");

            // Push quiet audio (~-26 dB, amplitude 0.05) -> expect Quiet (Green) state!
            let quiet_pcm = make_sine_stereo(48_000, 960, 0.05);
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut quiet_ok = false;
            while Instant::now() < deadline {
                client.push_audio("Streamo Mic", 48_000, 2, quiet_pcm.clone()).unwrap();
                if let Some(frame) = client.poll_source_frame(inst) {
                    let center = (16 * 32 + 16) * 4;
                    let (b, g, r, a) = (
                        frame.bgra[center],
                        frame.bgra[center + 1],
                        frame.bgra[center + 2],
                        frame.bgra[center + 3],
                    );
                    if g > 180 && r < 80 && b < 80 && a > 200 {
                        quiet_ok = true;
                        eprintln!("TalkTure Quiet frame verified: BGRA=({b},{g},{r},{a})");
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(quiet_ok, "TalkTure did not switch to Quiet (green) state on quiet mic input");

            // Push loud audio (~-3 dB, amplitude 0.7) -> expect Loud (Blue) state!
            let loud_pcm = make_sine_stereo(48_000, 960, 0.7);
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut loud_ok = false;
            while Instant::now() < deadline {
                client.push_audio("Streamo Mic", 48_000, 2, loud_pcm.clone()).unwrap();
                if let Some(frame) = client.poll_source_frame(inst) {
                    let center = (16 * 32 + 16) * 4;
                    let (b, g, r, a) = (
                        frame.bgra[center],
                        frame.bgra[center + 1],
                        frame.bgra[center + 2],
                        frame.bgra[center + 3],
                    );
                    if b > 180 && r < 80 && g < 80 && a > 200 {
                        loud_ok = true;
                        eprintln!("TalkTure Loud frame verified: BGRA=({b},{g},{r},{a})");
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(loud_ok, "TalkTure did not switch to Loud (blue) state on loud mic input");
            client.destroy_source(inst);
        }
    }

    // 2. Validate OBS third-party Audio Filter (`gain_filter`) and Video `gs_effect` Filter (`color_filter_v2`)
    if let Some((flt_bin, flt_data)) = find_obs_filters() {
        let res = client.load_plugin("obs-filters", &flt_bin, &flt_data).unwrap();
        assert!(res.loaded, "obs-filters failed to load: {:?}", res.error);
        eprintln!("obs-filters loaded: {} items", res.registered_items.len());

        // Audio filter: +6.02 dB gain (~2.0x amplitude)
        let af = client
            .create_audio_filter("gain_filter", "Test Gain", json!({ "db": 6.0206 }))
            .unwrap();
        let input = make_sine_stereo(48_000, 480, 0.25);
        let output = client.process_audio_filter(af, 48_000, 2, input.clone()).unwrap();
        assert_eq!(output.len(), input.len());
        let in_peak = input.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        let out_peak = output.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        eprintln!("OBS gain_filter verified: in_peak={in_peak:.3} -> out_peak={out_peak:.3}");
        assert!(
            out_peak > in_peak * 1.8 && out_peak < in_peak * 2.2,
            "expected ~2x gain, got in={in_peak} out={out_peak}"
        );
        client.destroy_audio_filter(af);

        // Video gs_effect filter: color_filter_v2 (brightness boost on dark gray frame)
        if gfx_ready {
            let vf = client
                .create_video_filter(
                    "color_filter_v2",
                    "Test Color",
                    json!({ "brightness": 0.5 }),
                )
                .unwrap();
            let mut input_bgra = vec![0u8; 32 * 32 * 4];
            for px in input_bgra.as_chunks_mut::<4>().0 {
                px[0] = 64;
                px[1] = 64;
                px[2] = 64;
                px[3] = 255;
            }
            let out = client.process_video_filter_frame(vf, 32, 32, &input_bgra).unwrap();
            assert_eq!((out.width, out.height), (32, 32));
            let center = (16 * 32 + 16) * 4;
            let (b, g, r, a) = (
                out.bgra[center],
                out.bgra[center + 1],
                out.bgra[center + 2],
                out.bgra[center + 3],
            );
            eprintln!("OBS color_filter_v2 verified: in=(64,64,64,255) -> out=({b},{g},{r},{a})");
            assert!(r > 120 && g > 120 && b > 120, "expected brightened pixels, got ({b},{g},{r},{a})");
            client.destroy_video_filter(vf);
        }
    }

    drop(client);
    let _ = std::fs::remove_dir_all(&tmp);
}
