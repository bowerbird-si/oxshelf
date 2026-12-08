//! Fuzzes `ZipExportReader` untrusted portable ZIP archive extraction, Zip-Slip/symlink
//! rejection, size budgets, and `data.json` schema validation (T17).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use oxshelf_core::exports::ZipExportReader;

const UPLOAD_LIMIT: u64 = 32 * 1024;

fuzz_target!(|data: &[u8]| {
    if data.len() > 64 * 1024 {
        return;
    }
    if let Ok(reader) = ZipExportReader::validate(data, UPLOAD_LIMIT) {
        let count = usize::from(reader.data.book.is_some())
            + usize::from(reader.data.chapter.is_some())
            + usize::from(reader.data.page.is_some());
        assert_eq!(count, 1);
    }
});
