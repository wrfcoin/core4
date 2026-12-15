//! Exercise the production behaviour and event handler over Noise/Yamux.
//! The other end has no application protocols or chain traffic.
use super::{BehaviourHarness, WrfcoinBehaviourEvent};
use libp2p::{
    Swarm, Transport,
    core::{transport::MemoryTransport, upgrade},
    futures::StreamExt,
    identity::Keypair,
    noise, ping,
    swarm::{Config, SwarmEvent, behaviour::toggle::Toggle},
    yamux,
};
use std::time::{Duration, Instant};

fn ping_closes() -> u64 {
    wrfcoin_shared_protocol::monitoring::CORE_METRICS
        .registry
        .gather()
        .into_iter()
        .find(|metric| metric.name() == "wrfcoin_p2p_ping_closes_total")
        .expect("ping close counter must be registered")
        .get_metric()
        .first()
        .expect("unlabelled counter")
        .get_counter()
        .value() as u64
}

async fn connect(h: &mut BehaviourHarness, supports_ping: bool) -> Swarm<Toggle<ping::Behaviour>> {
    let key = Keypair::generate_ed25519();
    let transport = MemoryTransport::default()
        .upgrade(upgrade::Version::V1)
        .authenticate(noise::Config::new(&key).unwrap())
        .multiplex(yamux::Config::default())
        .boxed();
    // Without a background executor, stopping polling leaves the connection
    // open but unable to reply. This models a silent path without a FIN.
    let mut peer = Swarm::new(
        transport,
        Toggle::from(supports_ping.then(ping::Behaviour::default)),
        key.public().to_peer_id(),
        Config::without_executor().with_idle_connection_timeout(Duration::from_secs(180)),
    );
    peer.listen_on("/memory/0".parse().unwrap()).unwrap();
    loop {
        if let SwarmEvent::NewListenAddr { address, .. } = peer.select_next_some().await {
            h.swarm.dial(address).unwrap();
            return peer;
        }
    }
}

#[tokio::test]
#[serial_test::serial(ping_closes)]
async fn idle_pings_repeat_and_a_silent_connection_is_closed() {
    tokio::time::timeout(Duration::from_secs(40), async {
        let (mut h, _rx) = BehaviourHarness::new();
        // Accelerate only the permanent outage test. The stall test below
        // exercises the production timings without overriding the behaviour.
        h.swarm.behaviour_mut().ping = ping::Behaviour::new(
            ping::Config::new()
                .with_interval(Duration::from_secs(1))
                .with_timeout(Duration::from_secs(2)),
        );
        let mut peer = connect(&mut h, true).await;
        let mut first = None;
        let mut stalled = false;
        let mut failed = None;
        loop {
            tokio::select! {
                _ = peer.select_next_some(), if !stalled => {},
                event = h.swarm.select_next_some() => match event {
                    SwarmEvent::Behaviour(WrfcoinBehaviourEvent::Ping(pong)) => {
                        assert_eq!(&pong.peer, peer.local_peer_id());
                        if pong.result.is_ok() {
                            let now = Instant::now();
                            if let Some(start) = first {
                                assert!(now.duration_since(start) >= Duration::from_millis(900));
                                stalled = true;
                            } else {
                                first = Some(now);
                            }
                        } else {
                            assert!(stalled, "failed while responder was live: {:?}", pong.result);
                            failed = Some(pong.connection);
                        }
                        let before = ping_closes();
                        h.dispatch(WrfcoinBehaviourEvent::Ping(pong)).await;
                        assert_eq!(ping_closes(), before + u64::from(failed.is_some()));
                    }
                    SwarmEvent::ConnectionClosed { connection_id, peer_id, cause, .. } => {
                        assert!(cause.is_none(), "expected a local close, got {cause:?}");
                        assert_eq!(failed, Some(connection_id));
                        assert_eq!(&peer_id, peer.local_peer_id());
                        assert!(!h.swarm.is_connected(&peer_id));
                        // A late failure for a vanished connection starts no close.
                        let before = ping_closes();
                        h.dispatch(WrfcoinBehaviourEvent::Ping(ping::Event {
                            peer: peer_id, connection: connection_id, result: Err(ping::Failure::Timeout),
                        })).await;
                        assert_eq!(ping_closes(), before);
                        return;
                    }
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("two pings, timeout and connection closure");
}

#[tokio::test]
#[serial_test::serial(ping_closes)]
async fn older_peer_without_ping_stays_connected() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (mut h, _rx) = BehaviourHarness::new();
        let mut peer = connect(&mut h, false).await;
        let mut unsupported = false;
        loop {
            tokio::select! {
                _ = peer.select_next_some() => {},
                _ = tokio::time::sleep(Duration::from_millis(250)), if unsupported => {
                    assert!(h.swarm.is_connected(peer.local_peer_id()));
                    return;
                },
                event = h.swarm.select_next_some() => match event {
                    SwarmEvent::Behaviour(WrfcoinBehaviourEvent::Ping(pong)) => {
                        assert!(matches!(pong.result, Err(ping::Failure::Unsupported)));
                        let before = ping_closes();
                        h.dispatch(WrfcoinBehaviourEvent::Ping(pong)).await;
                        assert_eq!(ping_closes(), before);
                        unsupported = true;
                    }
                    SwarmEvent::ConnectionClosed { .. } => panic!("legacy peer disconnected"),
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("legacy protocol negotiation");
}

/// Stop the remote runtime immediately after a successful exchange. Poll
/// the local swarm throughout, including while its next ping is outstanding.
#[tokio::test]
async fn runtime_stall_below_ping_timeout_recovers_on_the_same_link() {
    tokio::time::timeout(Duration::from_secs(80), async {
        let (mut h, _rx) = BehaviourHarness::new();
        let mut peer = connect(&mut h, true).await;
        let mut first = None;
        let mut paused = false;
        let resume = tokio::time::sleep(Duration::ZERO);
        tokio::pin!(resume);
        loop {
            tokio::select! {
                _ = peer.select_next_some(), if !paused => {},
                _ = &mut resume, if paused => paused = false,
                event = h.swarm.select_next_some() => match event {
                    SwarmEvent::Behaviour(WrfcoinBehaviourEvent::Ping(pong)) => {
                        assert!(pong.result.is_ok(), "ping failed during stall: {:?}", pong.result);
                        if let Some((id, start)) = first {
                            assert_eq!(pong.connection, id);
                            assert!(Instant::now().duration_since(start) >= Duration::from_secs(55));
                            assert!(h.swarm.is_connected(peer.local_peer_id()));
                            return;
                        }
                        first = Some((pong.connection, Instant::now()));
                        h.dispatch(WrfcoinBehaviourEvent::Ping(pong)).await;
                        paused = true;
                        resume.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(55));
                    }
                    SwarmEvent::ConnectionClosed { .. } => panic!("closed during runtime stall"),
                    _ => {}
                }
            }
        }
    }).await.expect("peer must resume on the original connection");
}
