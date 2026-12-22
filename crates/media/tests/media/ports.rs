use aria_media::{MediaError, PortPool};

#[test]
fn port_pool_exhaustion_is_error_not_panic() {
    let pool = PortPool::new(40_000, 40_007).unwrap();
    let leases: Vec<_> = (0..4).map(|_| pool.lease().unwrap()).collect();
    assert!(
        leases
            .iter()
            .all(|l| l.rtp_port() % 2 == 0 && l.rtcp_port() == l.rtp_port() + 1)
    );
    assert!(matches!(pool.lease(), Err(MediaError::PortsExhausted)));
    drop(leases);
    assert_eq!(pool.available(), 4, "leases return their ports");
    assert!(pool.lease().is_ok());
}

#[test]
fn the_default_range_is_32000_to_33999() {
    let pool = PortPool::default_range();
    assert_eq!(pool.available(), 1000);
    let lease = pool.lease().unwrap();
    assert!((32_000..34_000).contains(&lease.rtp_port()));
}

#[test]
fn a_bad_range_is_refused() {
    assert!(PortPool::new(40_001, 40_000).is_err());
    assert!(
        PortPool::new(40_001, 40_001).is_err(),
        "no even port with its pair"
    );
}

#[test]
fn a_port_can_be_leased_again_by_number_once_free() {
    let pool = PortPool::new(40_100, 40_103).unwrap();
    let lease = pool.lease().unwrap();
    let port = lease.rtp_port();
    assert!(pool.lease_port(port).is_none(), "in use");
    drop(lease);
    assert_eq!(pool.lease_port(port).map(|l| l.rtp_port()), Some(port));
    assert!(pool.lease_port(1).is_none(), "not ours");
}
