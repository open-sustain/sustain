// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Whether the computer runs on battery, so heavy background work can
//! wait for mains power (#425).
//!
//! UPower's `OnBattery` property is the desktop's own answer: GNOME's
//! battery indicator shows it, and UPower already weighs every supply
//! (mains, USB-C power delivery, a UPS). A `sustain-power` thread reads it
//! on the system bus and follows its changes, so nothing polls. The
//! caller's sink hears the first value and then every change, on that
//! thread. Without UPower (a minimal install, a container) the sink hears
//! nothing, and Sustain carries on as on mains power.
//!
//! Dropping the monitor stops the thread, whatever it is waiting on.

use std::thread::{self, JoinHandle};

use futures_lite::{FutureExt, StreamExt};

#[zbus::proxy(
    interface = "org.freedesktop.UPower",
    default_service = "org.freedesktop.UPower",
    default_path = "/org/freedesktop/UPower"
)]
trait UPower {
    #[zbus(property)]
    fn on_battery(&self) -> zbus::Result<bool>;
}

/// Follows whether the computer runs on battery.
pub struct PowerSourceMonitor {
    shutdown_tx: async_channel::Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl PowerSourceMonitor {
    /// Start following the power source, telling `on_battery_changed`
    /// whether the computer runs on battery: once when UPower first
    /// answers, then on every change. Returns at once; the bus is reached
    /// on the monitor's own thread. Fails only if that thread cannot be
    /// spawned.
    pub fn start(on_battery_changed: impl Fn(bool) + Send + 'static) -> std::io::Result<Self> {
        let (shutdown_tx, shutdown_rx) = async_channel::bounded::<()>(1);
        let worker = thread::Builder::new()
            .name("sustain-power".to_owned())
            .spawn(move || {
                async_io::block_on(async move {
                    let follow = async {
                        if let Err(error) = follow_on_battery(on_battery_changed).await {
                            eprintln!("Sustain: battery detection disabled: {error}");
                        }
                    };
                    let stopped = async {
                        let _ = shutdown_rx.recv().await;
                    };
                    follow.or(stopped).await;
                });
            })?;
        Ok(Self {
            shutdown_tx,
            worker: Some(worker),
        })
    }
}

impl Drop for PowerSourceMonitor {
    fn drop(&mut self) {
        self.shutdown_tx.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

async fn follow_on_battery(on_battery_changed: impl Fn(bool) + Send) -> zbus::Result<()> {
    let connection = zbus::Connection::system().await?;
    let upower = UPowerProxy::new(&connection).await?;
    // Subscribed before the first read, so no change slips in between.
    let mut changes = upower.receive_on_battery_changed().await;
    let on_battery = upower.on_battery().await?;
    on_battery_changed(on_battery);
    while let Some(change) = changes.next().await {
        let on_battery = change.get().await?;
        on_battery_changed(on_battery);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::PowerSourceMonitor;

    #[test]
    fn dropping_the_monitor_stops_it_promptly() {
        let monitor = PowerSourceMonitor::start(|_| {}).expect("spawn the monitor thread");
        let dropped = Instant::now();

        drop(monitor);

        assert!(dropped.elapsed() < Duration::from_secs(2));
    }
}
