//! The newtypes `BlockNo` and `Retention`.

use tardis_epoch::{BlockNo, Retention};

#[test]
fn retention_rejects_zero() {
    assert_eq!(Retention::new(0), None);
}

#[test]
fn retention_keeps_its_count() {
    for k in [1, 8, u64::MAX] {
        let r = Retention::new(k).expect("non-zero retention");
        assert_eq!(r.get(), k);
        assert_eq!(r.to_string(), k.to_string());
    }
}

#[test]
fn block_numbers_order_and_print_as_numbers() {
    let a = BlockNo(3);
    let b = BlockNo(12);
    assert!(a < b);
    assert_eq!(a, BlockNo(3));
    assert_eq!(b.to_string(), "12");
}
