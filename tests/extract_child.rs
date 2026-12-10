//! `vinosearch extract`, the child the indexer runs for every document,
//! through the built binary.

use std::io::Write;
use std::process::{Command, Stdio};

fn extract(name: &str, input: &[u8]) -> std::process::Output {
    extract_with(&[name], input)
}

fn extract_with(args: &[&str], input: &[u8]) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_vinosearch"))
        .arg("extract")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn chunks_come_back_as_json() {
    let out = extract("/x/a.csv", b"n,payee\n1,shop\n2,cafe\n");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        out,
        serde_json::json!({ "parts": 1, "chunks": [[2, "n,payee\n1,shop\n2,cafe\n"]] })
    );
}

#[test]
fn a_run_of_parts_comes_back_with_the_count() {
    let mut csv = String::from("n,text\n");
    for i in 0..1000 {
        csv.push_str(&format!("{i},{}\n", "w".repeat(600 + i % 7)));
    }
    let out = extract_with(
        &["/x/a.csv", "--from", "300", "--count", "30"],
        csv.as_bytes(),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let chunks = out["chunks"].as_array().unwrap();
    assert!(
        out["parts"].as_u64().unwrap() > 300,
        "1,000 rows of ~600 bytes are a chunk each, 1,000 chunks in 334 parts: {}",
        out["parts"]
    );
    assert!(!chunks.is_empty() && chunks.len() <= 90, "{}", chunks.len());
}

#[test]
fn a_broken_document_is_an_error_on_stderr() {
    let out = extract("/x/a.pdf", b"not a pdf");
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&out.stderr).starts_with("error: "),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_document_over_the_size_cap_is_refused() {
    let over_max_document_bytes = vec![b'a'; (32 << 20) + 1];
    let out = extract("/x/a.csv", &over_max_document_bytes);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("bytes"));
}

#[test]
fn a_pdf_scan_comes_back_with_its_page_numbers() {
    // One page drawing a 1x1 image and no text: a scan.
    let pdf = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /XObject << /Im1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n\
4 0 obj\n<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\x00\nendstream\nendobj\n\
5 0 obj\n<< /Length 10 >>\nstream\n/Im1 Do Q\n\nendstream\nendobj\n\
trailer\n<< /Root 1 0 R >>\n%%EOF\n";
    let out = extract("/x/scan.pdf", pdf);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        out,
        serde_json::json!({ "parts": 1, "chunks": [], "scanned": [1] })
    );
}
