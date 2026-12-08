//! Fuzzes `ZipExportReader` untrusted portable ZIP archive extraction, Zip-Slip/symlink
//! rejection, size budgets, and `data.json` schema validation (T17).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = oxshelf_core::fuzzing::zip_import_reader(data);
});
