//! Hardware check: change the sample rate of a running TX-capable device, then receive and
//! transmit at the new rate.
//! usage: rate_change PROFILE.toml NEW_RATE [TNC2 frame to transmit after the change]
//! Receive is checked by frames arriving on the first channel during the wait (send some).
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use engine::{EngineCmd, EngineEvent};

fn status(h: &engine::runner::DeviceHandle) -> engine::DeviceStatus {
    h.taps.status.lock().unwrap().clone()
}

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let profile = config::Profile::load(std::path::Path::new(&a[1]))?;
    let new_rate: f64 = a[2].parse()?;
    let (ev_tx, ev_rx) = std::sync::mpsc::channel();
    let running =
        engine::Engine::new(&profile)?.start(Arc::new(AtomicBool::new(false)), Some(ev_tx))?;
    let h = &running.handles[0];
    let drain = || {
        while let Ok(ev) = ev_rx.try_recv() {
            match ev {
                EngineEvent::Frame { .. } => {}
                other => println!("  event: {other:?}"),
            }
        }
    };
    std::thread::sleep(Duration::from_secs(3));
    let s = status(h);
    println!(
        "before: rate {} can_tx {} armed {} error {:?}",
        s.sample_rate, s.can_tx, s.tx_armed, s.error
    );
    drain();

    let t = std::time::Instant::now();
    h.send(EngineCmd::SetSampleRate(new_rate));
    std::thread::sleep(Duration::from_secs(3));
    let s = status(h);
    println!(
        "after {:.1}s: rate {} can_tx {} armed {} error {:?}",
        t.elapsed().as_secs_f64(),
        s.sample_rate,
        s.can_tx,
        s.tx_armed,
        s.error
    );
    drain();

    let frames0 = status(h).channels[0].frames;
    println!("receiving for 15 s at the new rate…");
    std::thread::sleep(Duration::from_secs(15));
    let c = &status(h).channels[0];
    println!(
        "received {} frames ({} bad FCS total)",
        c.frames - frames0,
        c.bad_fcs
    );
    drain();

    if let Some(tnc2) = a.get(3) {
        let data = framing::ax25::parse_tnc2(tnc2).map_err(|e| anyhow::anyhow!("{e}"))?;
        h.send(EngineCmd::Transmit { channel: 0, data });
        std::thread::sleep(Duration::from_secs(4));
        let c = &status(h).channels[0];
        println!("transmit: sent {} refused {}", c.tx_sent, c.tx_refused);
        drain();
    }
    running.stop();
    for r in running.join()? {
        for c in r.channels {
            println!("finished: {c:?}");
        }
    }
    Ok(())
}
