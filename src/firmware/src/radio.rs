//! The ESP-NOW adapter: packets from peers go to the gateway, and the gateway's packets go out,
//! HELLO broadcast and FRAMES unicast to each online peer.

use embassy_futures::select::select;
use embassy_time::{Instant, Timer};
use esp_hal::peripherals::WIFI;
use esp_radio::esp_now::{
    BROADCAST_ADDRESS, EspNowReceiver, EspNowSender, EspNowWifiInterface, PeerInfo, PhyMode,
    RateConfig, WifiPhyRate,
};
use esp_radio::wifi::WifiController;
use log::{error, warn};
use static_cell::StaticCell;
use wcan_core::gateway::Outgoing;
use wcan_core::peers::{MAX_PEERS, Mac};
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

/// Starts Wi-Fi and ESP-NOW on the configured channel, with every peer at the configured rate.
pub fn start(wifi: WIFI<'static>, settings: &Settings) -> Option<(EspNowSender, EspNowReceiver)> {
    let controller = WifiController::new(wifi, Default::default())
        .inspect_err(|e| error!("Wi-Fi start failed: {e:?}"))
        .ok()?;
    let esp_now = CONTROLLER.init(controller).esp_now();
    if let Err(e) = esp_now.set_channel(settings.channel) {
        error!("ESP-NOW channel {}: {e:?}", settings.channel);
        return None;
    }
    for mac in settings.peers() {
        let peer = PeerInfo {
            interface: EspNowWifiInterface::Station,
            peer_address: *mac,
            lmk: None,
            channel: None,
            encrypt: false,
        };
        if let Err(e) = esp_now.add_peer(peer) {
            error!("ESP-NOW peer: {e:?}");
            continue;
        }
        if let Err(e) = esp_now.set_peer_rate(mac, rate(settings.phy_rate)) {
            warn!("ESP-NOW rate {}: {e:?}", settings.phy_rate.name());
        }
    }
    let (_manager, sender, receiver) = esp_now.split();
    Some((sender, receiver))
}

#[embassy_executor::task]
pub async fn receive(mut rx: EspNowReceiver) {
    loop {
        let r = rx.receive_async().await;
        let rssi = r.info.rx_control.rssi.clamp(i8::MIN as i32, i8::MAX as i32) as i8;
        with_board(|b| b.on_air_packet(&r.info.src_address, r.data(), rssi, now_us()));
        // The frames go to the wire, and the node's answer to a request also to the air.
        WIRE_READY.signal(());
        AIR_READY.signal(());
        NODE_READY.signal(());
    }
}

#[embassy_executor::task]
pub async fn transmit(mut tx: EspNowSender) {
    let mut buf = [0u8; MAX_PAYLOAD];
    loop {
        let mut dest = [[0u8; 6]; MAX_PEERS];
        let next = with_board(|b| {
            let g = b.gateway_mut();
            let now = now_us();
            let out = g.poll_air(now, &mut buf);
            let mut n = 0;
            if let Some(Outgoing::Frames(_)) = out {
                for mac in g.online_peers(now) {
                    dest[n] = *mac;
                    n += 1;
                }
            }
            (out, n, g.next_deadline())
        });
        let Some((out, peers, deadline)) = next else {
            return;
        };
        match out {
            Some(Outgoing::Hello(len)) => {
                // A broadcast has no acknowledgement to count.
                let _ = tx.send_async(&BROADCAST_ADDRESS, &buf[..len]).await;
            }
            Some(Outgoing::Frames(len)) => {
                for mac in &dest[..peers] {
                    let ok = send(&mut tx, mac, &buf[..len]).await;
                    with_board(|b| b.gateway_mut().on_air_sent(ok));
                }
            }
            None => {
                select(Timer::at(Instant::from_micros(deadline)), AIR_READY.wait()).await;
            }
        }
    }
}

async fn send(tx: &mut EspNowSender, mac: &Mac, data: &[u8]) -> bool {
    tx.send_async(mac, data).await.is_ok()
}
