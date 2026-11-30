// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_index::hash::{content_hash, source_stat};

fn buffer() -> Vec<u8> {
    let mut v = vec![0u8; 200 << 20];
    for (i, b) in v.iter_mut().enumerate().step_by(4099) {
        *b = (i >> 5) as u8;
    }
    v
}

#[test]
fn content_hash_detects_a_middle_byte_change_in_a_200_mib_buffer() {
    let mut data = buffer();
    let before = content_hash(&data);
    assert_eq!(before, content_hash(&data));
    data[100 << 20] ^= 1;
    assert_ne!(before, content_hash(&data));
}

#[test]
fn content_hash_is_independent_of_thread_count() {
    let data = buffer();
    let hash_with = |threads| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(|| content_hash(&data))
    };
    assert_eq!(hash_with(1), hash_with(8));
}

#[test]
fn content_hash_depends_on_length() {
    assert_ne!(content_hash(&[]), content_hash(&[0]));
    assert_ne!(content_hash(&[0]), content_hash(&[0, 0]));
}

#[test]
fn source_stat_reports_length() {
    let dir = std::env::temp_dir().join(format!("rectilis-index-hash-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("f");
    std::fs::write(&path, b"abcde").unwrap();
    let (len, mtime) = source_stat(&path).unwrap();
    assert_eq!(len, 5);
    assert!(mtime > 0);
    std::fs::remove_dir_all(&dir).unwrap();
}
