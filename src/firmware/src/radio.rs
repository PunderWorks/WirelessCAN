//! The ESP-NOW adapter: packets received go to the gateway, and the gateway's packets go out, the
//! ANNOUNCE broadcast and each HELLO and FRAMES unicast to its peer. Peers are registered with
//! ESP-NOW when the gateway first sends to them, and unregistered when it replaces them.

use embassy_futures::select::select;
use embassy_time::{Instant, Timer};
use esp_hal::peripherals::WIFI;
use esp_radio::esp_now::{
    BROADCAST_ADDRESS, EspNowManager, EspNowReceiver, EspNowSender, EspNowWifiInterface, PeerInfo,
    PhyMode, RateConfig, WifiPhyRate,
};
use esp_radio::wifi::WifiController;
use log::{error, warn};
use static_cell::StaticCell;
use wcan_core::gateway::Outgoing;
use wcan_core::peers::Mac;
use wcan_core::protocol::MAX_PAYLOAD;
use wcan_core::settings::{PhyRate, Settings};

use crate::shared::{AIR_READY, NODE_READY, WIRE_READY, now_us, with_board};

static CONTROLLER: StaticCell<WifiController<'static>> = StaticCell::new();

fn rate(r: PhyRate) -> RateConfig {
    let (phy_mode, rate) = match r {
        PhyRate::B1M => (PhyMode::_11b, WifiPhyRate::Rate1mL),
        PhyRate::B2M => (PhyMode::_11b, WifiPhyRate::Rate2mS),
        PhyRate::B5M5 => (PhyMode::_11b, WifiPhyRate::Rate5mS),
        PhyRate::B11M => (PhyMode::_11b, WifiPhyRate::Rate11mS),
        PhyRate::G6M => (PhyMode::_11g, WifiPhyRate::Rate6m),
        PhyRate::G12M => (PhyMode::_11g, WifiPhyRate::Rate12m),
        PhyRate::G24M => (PhyMode::_11g, WifiPhyRate::Rate24m),
        PhyRate::G54M => (PhyMode::_11g, WifiPhyRate::Rate54m),
    };
    RateConfig {
        phy_mode,
        rate,
        ersu: false,
        dcm: false,
    }
}

/// Starts Wi-Fi and ESP-NOW on the configured channel.
pub fn start(
    wifi: WIFI<'static>,
    settings: &Settings,
) -> Option<(EspNowManager, EspNowSender, EspNowReceiver)> {
    let controller = WifiController::new(wifi, Default::default())
        .inspect_err(|e| error!("Wi-Fi start failed: {e:?}"))
        .ok()?;
    let esp_now = CONTROLLER.init(controller).esp_now();
    if let Err(e) = esp_now.set_channel(settings.channel) {
        error!("ESP-NOW channel {}: {e:?}", settings.channel);
        return None;
    }
    Some(esp_now.split())
}

#[embassy_executor::task]
pub async fn receive(mut rx: EspNowReceiver) {
    loop {
        let r = rx.receive_async().await;
        let rssi = r.info.rx_control.rssi.clamp(i8::MIN as i32, i8::MAX as i32) as i8;
        with_board(|b| b.on_air_packet(&r.info.src_address, r.data(), rssi, now_us()));
        // The frames go to the wire, the node's answer to a request also to the air, and a new
        // peer is owed a HELLO.
        WIRE_READY.signal(());
        AIR_READY.signal(());
        NODE_READY.signal(());
    }
}

#[embassy_executor::task]
pub async fn transmit(manager: EspNowManager, mut tx: EspNowSender, phy_rate: PhyRate) {
    let mut buf = [0u8; MAX_PAYLOAD];
    loop {
        let next = with_board(|b| {
            let g = b.gateway_mut();
            let removed = g.take_removed();
            let out = g.poll_air(now_us(), &mut buf);
            (removed, out, g.next_deadline())
        });
        let Some((removed, out, deadline)) = next else {
            return;
        };
        if let Some(mac) = removed
            && manager.peer_exists(&mac)
            && let Err(e) = manager.remove_peer(&mac)
        {
            warn!("ESP-NOW remove peer: {e:?}");
        }
        match out {
            Some(Outgoing::Broadcast(len)) => {
                // A broadcast has no acknowledgement to count.
                let _ = tx.send_async(&BROADCAST_ADDRESS, &buf[..len]).await;
            }
            Some(Outgoing::Unicast { to, len }) => {
                let ok = register(&manager, &to, phy_rate)
                    && tx.send_async(&to, &buf[..len]).await.is_ok();
                with_board(|b| b.gateway_mut().on_air_sent(ok));
            }
            None if removed.is_none() => {
                select(Timer::at(Instant::from_micros(deadline)), AIR_READY.wait()).await;
            }
            None => {}
        }
    }
}

/// Makes sure ESP-NOW knows `mac` as a peer, at the configured rate. False if it can't.
fn register(manager: &EspNowManager, mac: &Mac, phy_rate: PhyRate) -> bool {
    if manager.peer_exists(mac) {
        return true;
    }
    let peer = PeerInfo {
        interface: EspNowWifiInterface::Station,
        peer_address: *mac,
        lmk: None,
        channel: None,
        encrypt: false,
    };
    if let Err(e) = manager.add_peer(peer) {
        error!("ESP-NOW add peer: {e:?}");
        return false;
    }
    if let Err(e) = manager.set_peer_rate(mac, rate(phy_rate)) {
        warn!("ESP-NOW rate {}: {e:?}", phy_rate.name());
    }
    true
}
