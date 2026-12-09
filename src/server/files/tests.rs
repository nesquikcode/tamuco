//! Tests for staged uploads and stored-file helpers.

use std::{
    fs,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::protocol::{FILE_CHUNK_SIZE, SHA256_HEX_LEN};
use crate::server::crypto::{self, MasterKey};

use super::storage::{encode_hex, write_metadata};
use super::*;

fn test_master_key() -> MasterKey {
    MasterKey::from_bytes([0x21; 32])
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tamuco-files-{name}-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn upload_all(dir: &Path, uploader: Uuid, bytes: &[u8]) -> UploadOutcome {
    let sha256 = encode_hex(&Sha256::digest(bytes));
    let mut uploads = UploadManager::new(Some(test_master_key()));
    let mut offset = 0;
    loop {
        let end = (offset + FILE_CHUNK_SIZE).min(bytes.len());
        let outcome = uploads.handle_chunk(
            dir,
            uploader,
            &sha256,
            offset as u64,
            bytes.len() as u64,
            &bytes[offset..end],
        );
        offset = end;
        if offset >= bytes.len() {
            return outcome;
        }
        assert!(matches!(outcome, UploadOutcome::Ongoing));
    }
}

#[test]
fn upload_and_read_roundtrip() {
    let dir = temp_dir("roundtrip");
    let uploader = Uuid::new_v4();
    let bytes = vec![7u8; FILE_CHUNK_SIZE * 2 + 11];

    match upload_all(&dir, uploader, &bytes) {
        UploadOutcome::Stored { total_size } => assert_eq!(total_size, bytes.len() as u64),
        _ => panic!("upload did not finish"),
    }

    let sha256 = encode_hex(&Sha256::digest(&bytes));
    assert!(has_file(&dir, &sha256));
    let key = test_master_key();
    assert_eq!(
        read_metadata(&dir, &sha256, Some(&key)).unwrap()["size"],
        bytes.len() as u64
    );
    let raw_meta = fs::read(dir.join(format!("{sha256}.meta"))).unwrap();
    assert!(crypto::is_envelope(&raw_meta));

    let (more, chunk) = read_chunk(&dir, &sha256, 0).unwrap();
    assert!(more);
    assert_eq!(chunk, bytes[..FILE_CHUNK_SIZE]);

    let last_offset = (bytes.len() - 11) as u64;
    let (more, chunk) = read_chunk(&dir, &sha256, last_offset).unwrap();
    assert!(!more);
    assert_eq!(chunk, bytes[last_offset as usize..]);
}

#[test]
fn repeated_chunk_is_accepted() {
    let dir = temp_dir("repeat");
    let uploader = Uuid::new_v4();
    let bytes = vec![1u8; 100];
    let sha256 = encode_hex(&Sha256::digest(&bytes));
    let mut uploads = UploadManager::new(Some(test_master_key()));

    assert!(matches!(
        uploads.handle_chunk(&dir, uploader, &sha256, 0, 100, &bytes[..40]),
        UploadOutcome::Ongoing
    ));
    // Lost acknowledgement: the same chunk is sent again.
    assert!(matches!(
        uploads.handle_chunk(&dir, uploader, &sha256, 0, 100, &bytes[..40]),
        UploadOutcome::Ongoing
    ));
    assert!(matches!(
        uploads.handle_chunk(&dir, uploader, &sha256, 40, 100, &bytes[40..]),
        UploadOutcome::Stored { total_size: 100 }
    ));
}

#[test]
fn reconnect_reopens_staging_and_accepts_retry() {
    let dir = temp_dir("reconnect");
    let uploader = Uuid::new_v4();
    let bytes = vec![8u8; 100];
    let sha256 = encode_hex(&Sha256::digest(&bytes));

    let mut first_connection = UploadManager::new(Some(test_master_key()));
    assert!(matches!(
        first_connection.handle_chunk(&dir, uploader, &sha256, 0, 100, &bytes[..40]),
        UploadOutcome::Ongoing
    ));
    drop(first_connection);

    let mut second_connection = UploadManager::new(Some(test_master_key()));
    // The retry of the already staged window rebuilds the hasher from disk.
    assert!(matches!(
        second_connection.handle_chunk(&dir, uploader, &sha256, 0, 100, &bytes[..40]),
        UploadOutcome::Ongoing
    ));
    assert!(matches!(
        second_connection.handle_chunk(&dir, uploader, &sha256, 40, 100, &bytes[40..]),
        UploadOutcome::Stored { total_size: 100 }
    ));
}

#[test]
fn gap_is_rejected() {
    let dir = temp_dir("gap");
    let uploader = Uuid::new_v4();
    let bytes = vec![2u8; 100];
    let sha256 = encode_hex(&Sha256::digest(&bytes));
    let mut uploads = UploadManager::new(Some(test_master_key()));

    assert!(matches!(
        uploads.handle_chunk(&dir, uploader, &sha256, 40, 100, &bytes[40..]),
        UploadOutcome::Rejected(_)
    ));
}

#[test]
fn hash_mismatch_is_rejected_and_staging_removed() {
    let dir = temp_dir("mismatch");
    let uploader = Uuid::new_v4();
    let bytes = vec![3u8; 64];
    let wrong = "0".repeat(SHA256_HEX_LEN);
    let mut uploads = UploadManager::new(Some(test_master_key()));

    assert!(matches!(
        uploads.handle_chunk(&dir, uploader, &wrong, 0, 64, &bytes),
        UploadOutcome::Rejected(_)
    ));
    assert!(!has_file(&dir, &wrong));
    assert!(!dir.join(format!(".tmp-{wrong}-{uploader}.part")).exists());
}

#[test]
fn interleaved_files_use_separate_sessions() {
    let dir = temp_dir("interleaved");
    let uploader = Uuid::new_v4();
    let first = vec![4u8; FILE_CHUNK_SIZE + 17];
    let second = vec![5u8; FILE_CHUNK_SIZE * 2 + 3];
    let first_sha = encode_hex(&Sha256::digest(&first));
    let second_sha = encode_hex(&Sha256::digest(&second));
    let mut uploads = UploadManager::new(Some(test_master_key()));

    let mut first_offset = 0;
    let mut second_offset = 0;
    let mut first_done = false;
    let mut second_done = false;

    while !first_done || !second_done {
        if !first_done {
            let end = (first_offset + FILE_CHUNK_SIZE).min(first.len());
            let outcome = uploads.handle_chunk(
                &dir,
                uploader,
                &first_sha,
                first_offset as u64,
                first.len() as u64,
                &first[first_offset..end],
            );
            first_offset = end;
            if first_offset >= first.len() {
                first_done = true;
                assert!(matches!(
                    outcome,
                    UploadOutcome::Stored { total_size } if total_size == first.len() as u64
                ));
            } else {
                assert!(matches!(outcome, UploadOutcome::Ongoing));
            }
        }

        if !second_done {
            let end = (second_offset + FILE_CHUNK_SIZE).min(second.len());
            let outcome = uploads.handle_chunk(
                &dir,
                uploader,
                &second_sha,
                second_offset as u64,
                second.len() as u64,
                &second[second_offset..end],
            );
            second_offset = end;
            if second_offset >= second.len() {
                second_done = true;
                assert!(matches!(
                    outcome,
                    UploadOutcome::Stored { total_size } if total_size == second.len() as u64
                ));
            } else {
                assert!(matches!(outcome, UploadOutcome::Ongoing));
            }
        }
    }

    assert!(has_file(&dir, &first_sha));
    assert!(has_file(&dir, &second_sha));
}

#[test]
fn legacy_plaintext_metadata_still_loads_and_is_upgraded_on_write() {
    let dir = temp_dir("legacy-meta");
    let sha256 = "a".repeat(SHA256_HEX_LEN);
    let path = dir.join(format!("{sha256}.meta"));
    let legacy = serde_json::json!({
        "sha256": sha256,
        "size": 12,
        "stored_at_ms": 1,
    });
    fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();

    let key = test_master_key();
    assert_eq!(
        read_metadata(&dir, &sha256, Some(&key)).unwrap()["size"],
        12
    );
    assert!(!crypto::is_envelope(&fs::read(&path).unwrap()));

    write_metadata(&dir, Some(&key), &sha256, 34);

    let raw = fs::read(&path).unwrap();
    assert!(
        crypto::is_envelope(&raw),
        "the next metadata write must encrypt"
    );
    assert_eq!(
        read_metadata(&dir, &sha256, Some(&key)).unwrap()["size"],
        34
    );
    assert!(
        read_metadata(&dir, &sha256, None).is_none(),
        "encrypted metadata must not be readable without the key"
    );

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn metadata_with_a_wrong_key_is_not_readable() {
    let dir = temp_dir("wrong-meta-key");
    let sha256 = "b".repeat(SHA256_HEX_LEN);
    let key = test_master_key();
    write_metadata(&dir, Some(&key), &sha256, 7);

    let wrong = MasterKey::from_bytes([0x22; 32]);
    assert!(read_metadata(&dir, &sha256, Some(&wrong)).is_none());
    assert!(read_metadata(&dir, &sha256, Some(&key)).is_some());

    let _ = fs::remove_dir_all(dir);
}
