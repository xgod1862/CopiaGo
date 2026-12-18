//! Resolve the Windows *app* preference, independently of the taskbar color.
use copiago_core::settings::ThemePreference;
use windows_sys::{
    Win32::{
        Foundation::ERROR_SUCCESS,
        System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
    },
    w,
};

/// Avoid reading the registry on each transfer progress frame.
#[derive(Default)]
pub(super) struct Appearance {
    system_dark: Option<bool>,
}

impl Appearance {
    pub fn invalidate(&mut self) {
        self.system_dark = None;
    }

    pub fn dark(&mut self, preference: ThemePreference) -> bool {
        self.resolve(preference, windows_dark)
    }

    fn resolve(&mut self, preference: ThemePreference, read: impl FnOnce() -> bool) -> bool {
        match preference {
            ThemePreference::System => *self.system_dark.get_or_insert_with(read),
            manual => {
                self.invalidate();
                manual == ThemePreference::Dark
            }
        }
    }
}

fn windows_dark() -> bool {
    let mut light = 1u32;
    let mut bytes = size_of::<u32>() as u32;
    // SAFETY: Both names are static UTF-16 strings. The output is a single DWORD.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut light as *mut u32).cast(),
            &mut bytes,
        )
    };
    status == ERROR_SUCCESS && bytes == 4 && light == 0
}

#[test]
fn system_changes_and_manual_overrides() {
    use ThemePreference::*;
    let mut mode = Appearance::default();
    assert!(mode.resolve(System, || true));
    assert!(mode.resolve(System, || panic!("unexpected registry read")));
    mode.invalidate();
    assert!(!mode.resolve(System, || false));
    assert!(mode.resolve(Dark, || unreachable!()));
    mode.invalidate();
    assert!(mode.resolve(Dark, || unreachable!()));
    assert!(!mode.resolve(Light, || unreachable!()));
    assert!(mode.resolve(System, || true));
}
