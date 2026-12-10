use super::*;

fn complete() -> Coverage {
    Coverage {
        discovering: false,
        gaps: BTreeSet::new(),
    }
}

#[test]
fn counts_outstanding_versions_until_their_own_integrity_receipt() {
    let v1 = DeliveryProgress {
        session_key: "device/pi/store-a/s1",
        transfer: TransferBytes::new(100, 40),
    };
    let v2 = DeliveryProgress {
        session_key: v1.session_key,
        transfer: TransferBytes::new(10, 10),
    };
    let status = SyncProgress::from_outstanding(complete(), [v1, v2, v2]);
    assert_eq!(status.sessions_left, 1);
    assert_eq!(status.uploads_left, 3);
    assert_eq!(status.bytes_left, BytesLeft::Exact(60));

    let status = SyncProgress::from_outstanding(complete(), [v1]);
    assert_eq!(status.sessions_left, 1);
    assert_eq!(status.uploads_left, 1);
    let expired = DeliveryProgress {
        transfer: TransferBytes::new(100, 0),
        ..v1
    };
    let status = SyncProgress::from_outstanding(complete(), [expired]);
    assert_eq!(status.bytes_left, BytesLeft::Exact(100));

    let status = SyncProgress::from_outstanding(complete(), [v2]);
    assert_eq!(status.bytes_left, BytesLeft::Exact(0));
    assert!(!status.is_up_to_date());
    assert!(SyncProgress::from_outstanding(complete(), []).is_up_to_date());
}

#[test]
fn labels_partial_measurements_and_distinguishes_same_native_id_in_two_stores() {
    let planned = DeliveryProgress {
        session_key: "device/pi/store-a/s1",
        transfer: TransferBytes::new(100, 40),
    };
    let unplanned = DeliveryProgress {
        session_key: "device/pi/store-b/s1",
        transfer: None,
    };
    let status = SyncProgress::from_outstanding(Coverage::default(), [planned, unplanned]);
    assert_eq!(status.sessions_left, 2);
    assert_eq!(status.uploads_left, 2);
    assert_eq!(status.bytes_left, BytesLeft::Measured(60));
    assert!(!status.coverage.is_complete());
    assert!(!SyncProgress::from_outstanding(Coverage::default(), []).is_up_to_date());
    assert_eq!(
        SyncProgress::from_outstanding(complete(), [planned, unplanned]).bytes_left,
        BytesLeft::Measured(60)
    );
    assert_eq!(
        SyncProgress::from_outstanding(complete(), [unplanned]).bytes_left,
        BytesLeft::Unknown
    );
    assert_eq!(TransferBytes::new(100, 101), None);
}
