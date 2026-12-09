use super::*;

#[test]
fn a_sweep_waits_out_a_scan_and_gives_up_at_its_bound() {
    let gate = BlobGcGate::default();
    let scanning = gate.scanning();
    let also_scanning = gate.scanning();

    assert!(gate.try_sweep(Duration::from_millis(30)).is_none(), "a scan is running");

    drop((scanning, also_scanning));
    assert!(gate.try_sweep(Duration::ZERO).is_some(), "no scan is running");
}

#[test]
fn a_scan_waits_for_a_running_sweep() {
    let gate = Arc::new(BlobGcGate::default());
    let sweeping = gate.try_sweep(Duration::ZERO).expect("nothing is scanning");

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let scan = {
        let gate = Arc::clone(&gate);
        std::thread::spawn(move || {
            let _scanning = gate.scanning();
            let _ = done_tx.send(());
        })
    };
    assert!(
        done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "the scan started while the sweep held the gate"
    );

    drop(sweeping);
    scan.join().expect("the scan ends once the sweep is done");
    assert!(done_rx.try_recv().is_ok());
}

#[test]
fn a_registration_counts_until_it_is_dropped() {
    let gate = Arc::new(BlobGcGate::default());
    assert!(!gate.has_host(), "nothing registered yet");

    let first = gate.register_host();
    let second = gate.register_host();
    assert!(gate.has_host());

    drop(first);
    assert!(gate.has_host(), "the second host is still registered");
    drop(second);
    assert!(!gate.has_host());
}

#[test]
fn a_sweep_bound_too_long_to_represent_as_a_deadline_still_waits_for_the_scans() {
    let gate = Arc::new(BlobGcGate::default());
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let scan = {
        let gate = Arc::clone(&gate);
        std::thread::spawn(move || {
            let _scanning = gate.scanning();
            held_tx.send(()).expect("announce the scan");
            std::thread::sleep(Duration::from_millis(30));
        })
    };
    held_rx.recv().expect("the scan holds the gate");

    assert!(gate.try_sweep(Duration::MAX).is_some(), "the sweep waits out the scan");
    scan.join().expect("scan");
}
