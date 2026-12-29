//! Per-user registration. Only an explicit settings change takes over another copy.
use super::CLASS;
use crate::registry::{Key, status};
use std::{
    io,
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, ERROR_UNSUPPORTED_TYPE},
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ, RegDeleteTreeW, RegGetValueW,
    },
    UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify},
};

const VERB: &str = r"Software\Classes\*\shell\CopiaGo.Send";

fn clsid() -> String {
    format!("{{{CLASS:?}}}")
}
fn class() -> String {
    format!(r"Software\Classes\CLSID\{}", clsid())
}
fn server() -> String {
    format!(r"{}\LocalServer32", class())
}
fn command() -> String {
    format!(r"{VERB}\command")
}

fn launcher(exe: &Path) -> io::Result<String> {
    Ok(format!(
        r#""{}" --explorer-server"#,
        exe.to_str().ok_or(io::ErrorKind::InvalidInput)?
    ))
}

fn matches(root: HKEY, path: &str, name: &str, expected: &str) -> io::Result<bool> {
    let path: Vec<_> = path.encode_utf16().chain([0]).collect();
    let name: Vec<_> = name.encode_utf16().chain([0]).collect();
    let expected: Vec<_> = expected.encode_utf16().chain([0]).collect();
    let mut value = vec![0u16; expected.len()];
    let mut bytes = size_of_val(value.as_slice()) as u32;
    // SAFETY: Names are terminated, value contains exactly bytes writable bytes.
    let result = unsafe {
        RegGetValueW(
            root,
            path.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            value.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    match result {
        ERROR_SUCCESS => {
            Ok(value == expected && bytes as usize == size_of_val(expected.as_slice()))
        }
        ERROR_FILE_NOT_FOUND | ERROR_MORE_DATA | ERROR_UNSUPPORTED_TYPE => Ok(false),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

fn write(key: &Key, name: &str, value: &str) -> io::Result<()> {
    let value: Vec<_> = value
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    key.write(name, REG_SZ, &value)
}

fn remove(root: HKEY, path: &str) -> io::Result<()> {
    let path: Vec<_> = path.encode_utf16().chain([0]).collect();
    // SAFETY: Only private CopiaGo keys are removed below a live registry handle.
    let result = unsafe { RegDeleteTreeW(root, path.as_ptr()) };
    if result == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        status(result)
    }
}

fn disable(root: HKEY, exe: &Path) -> io::Result<()> {
    if matches(root, &server(), "", &launcher(exe)?)? {
        remove(root, VERB)?;
        remove(root, &class())?;
    }
    Ok(())
}

fn install(root: HKEY, exe: &Path, label: &str) -> io::Result<()> {
    let launcher = launcher(exe)?;
    let key = Key::create(root, &server(), KEY_SET_VALUE)?;
    write(&key, "", &launcher)?;
    let configure = || {
        let verb = Key::create(root, VERB, KEY_SET_VALUE)?;
        write(&verb, "MultiSelectModel", "Player")?;
        write(&verb, "Icon", &format!(r#""{}",0"#, exe.display()))?;
        write(&verb, "MUIVerb", label)?;
        write(
            &Key::create(root, &command(), KEY_SET_VALUE)?,
            "DelegateExecute",
            &clsid(),
        )
    };
    if let Err(error) = configure() {
        let _ = disable(root, exe);
        return Err(error);
    }
    Ok(())
}

fn enabled_in(root: HKEY, exe: &Path) -> io::Result<bool> {
    Ok(matches(root, &server(), "", &launcher(exe)?)?
        && matches(root, &command(), "DelegateExecute", &clsid())?
        && matches(root, VERB, "MultiSelectModel", "Player")?)
}

/// Is Explorer currently configured to start this exact copy of CopiaGo?
pub fn enabled() -> io::Result<bool> {
    enabled_in(HKEY_CURRENT_USER, &std::env::current_exe()?)
}

/// Install the single-selection and multi-selection verb, or remove this copy's registration.
pub fn set_enabled(enable: bool, label: &str) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    if enable {
        install(HKEY_CURRENT_USER, &exe, label)?;
    } else {
        disable(HKEY_CURRENT_USER, &exe)?;
    }
    // SAFETY: Association changes require no item identifiers.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::fixture::Fixture;

    #[test]
    fn upgrade_keeps_one_command_and_uninstall_respects_another_copy() {
        let fixture = Fixture::new();
        let root = fixture.handle();
        let installed = Path::new(r"C:\Program Files\CopiaGo\copiago.exe");
        let portable = Path::new(r"D:\我的文件\copiago.exe");
        assert_eq!(clsid(), "{5966BB35-9E5D-44EC-85DD-72B821319DCC}");
        assert!(!enabled_in(root, installed).unwrap());
        for _ in 0..2 {
            install(root, installed, "Send to phone").unwrap();
            assert!(enabled_in(root, installed).unwrap());
            assert!(!enabled_in(root, portable).unwrap());
        }
        install(root, portable, "发送到手机").unwrap();
        disable(root, installed).unwrap();
        assert!(enabled_in(root, portable).unwrap());
        assert!(matches(root, VERB, "MUIVerb", "发送到手机").unwrap());
        disable(root, portable).unwrap();
        assert!(!enabled_in(root, portable).unwrap());
        assert!(!matches(root, &command(), "DelegateExecute", &clsid()).unwrap());
    }
}
