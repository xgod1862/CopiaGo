use std::ptr::null;

use windows_sys::Win32::System::Registry::{KEY_QUERY_VALUE, RegQueryValueExW};
use windows_sys::core::PCWSTR;
use windows_sys::w;

use crate::registry::fixture::Fixture;

use super::*;

const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

fn read_value(key: &Key, name: PCWSTR) -> Option<Vec<u16>> {
    let mut actual = [0u16; 264];
    let mut bytes = size_of_val(&actual) as u32;
    let mut value_type = 0;
    // SAFETY: The handle is live, and all requested outputs are writable.
    let result = unsafe {
        RegQueryValueExW(
            key.0,
            name,
            null_mut(),
            &mut value_type,
            actual.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    (result == ERROR_SUCCESS && value_type == REG_SZ).then(|| actual[..bytes as usize / 2].to_vec())
}

fn missing(key: &Key, name: PCWSTR) -> bool {
    // SAFETY: The handle and registry name are valid. No data or size is requested.
    let result = unsafe {
        RegGetValueW(
            key.0,
            null(),
            name,
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            null_mut(),
        )
    };
    result == ERROR_FILE_NOT_FOUND
}

#[test]
fn the_pre_rename_value_is_honoured_then_replaced() {
    let registry = Fixture::new();
    let root = registry.handle();
    let command = startup_command(Path::new(r"C:\Programs\CopiaGo\copiago.exe"));
    let bytes = command
        .iter()
        .flat_map(|unit| unit.to_le_bytes())
        .collect::<Vec<_>>();
    let run = Key::create(root, RUN, KEY_QUERY_VALUE | KEY_SET_VALUE).unwrap();
    run.write("iPhoneClipboardPrototype", REG_SZ, &bytes)
        .unwrap();

    // An upgrade keeps the user's choice before the app rewrites it.
    assert!(enabled_in(root, &command).unwrap());

    set_in(root, Some(&command)).unwrap();
    assert!(missing(&run, w!("iPhoneClipboardPrototype")));
    assert_eq!(
        read_value(&run, w!("CopiaGo")).as_deref(),
        Some(&command[..])
    );

    run.write("iPhoneClipboardPrototype", REG_SZ, &bytes)
        .unwrap();
    set_in(root, None).unwrap();
    assert!(missing(&run, w!("iPhoneClipboardPrototype")));
    assert!(missing(&run, w!("CopiaGo")));
    assert!(!enabled_in(root, &command).unwrap());
}
