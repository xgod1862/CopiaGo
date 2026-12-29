//! File Explorer invokes a single out-of-process command for the whole selection.
//! The GUI's STA owns the class factory. No paths pass through argv or a spool file.
mod registration;

pub use registration::{enabled, set_enabled};
use std::{cell::RefCell, ffi::c_void, marker::PhantomData, path::PathBuf, rc::Rc};
use windows::{
    Win32::{
        Foundation::{CLASS_E_NOAGGREGATION, E_FAIL, E_POINTER, POINT},
        System::Com::{
            CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoInitializeEx, CoRegisterClassObject,
            CoRevokeClassObject, CoTaskMemFree, CoUninitialize, IClassFactory, IClassFactory_Impl,
            REGCLS_MULTIPLEUSE,
        },
        UI::Shell::{
            IExecuteCommand, IExecuteCommand_Impl, IObjectWithSelection, IObjectWithSelection_Impl,
            IShellItemArray, SIGDN_FILESYSPATH,
        },
    },
    core::{BOOL, GUID, IUnknown, Interface, PCWSTR, Ref, Result, implement},
};

const CLASS: GUID = GUID::from_u128(0x5966bb35_9e5d_44ec_85dd_72b821319dcc);

/// A bad item cancels the entire operation. Partial lists must never reach confirmation.
#[derive(Debug, PartialEq)]
pub enum Selection {
    Files(Vec<PathBuf>),
    Count,
    Unavailable,
}

type Submit = Rc<dyn Fn(Selection) -> bool>;

/// Revokes the class before leaving the same apartment in which it was registered.
pub struct Server {
    cookie: u32,
    _sta: PhantomData<Rc<()>>,
}

impl Server {
    /// Register on the GUI thread, which dispatches COM via its window message pump.
    pub fn start(submit: impl Fn(Selection) -> bool + 'static) -> Result<Self> {
        let factory: IClassFactory = Factory(Rc::new(submit)).into();
        // SAFETY: The GUI thread is STA, owns the factory and balances each successful init.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            match CoRegisterClassObject(&CLASS, &factory, CLSCTX_LOCAL_SERVER, REGCLS_MULTIPLEUSE) {
                Ok(cookie) => Ok(Self {
                    cookie,
                    _sta: PhantomData,
                }),
                Err(err) => {
                    CoUninitialize();
                    Err(err)
                }
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: Server is !Send, and its unique cookie came from the matching registration.
        unsafe {
            let _ = CoRevokeClassObject(self.cookie);
            CoUninitialize();
        }
    }
}

#[implement(IClassFactory, Agile = false)]
struct Factory(Submit);

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<'_, IUnknown>,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        if out.is_null() || iid.is_null() {
            return Err(E_POINTER.into());
        }
        if !outer.is_null() {
            // SAFETY: COM supplied writable output storage.
            unsafe { out.write(std::ptr::null_mut()) };
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let command: IExecuteCommand = Command {
            submit: self.0.clone(),
            items: RefCell::default(),
        }
        .into();
        // SAFETY: COM supplies an IID and writable out pointer. QueryInterface transfers a reference.
        unsafe { command.query(iid, out).ok() }
    }

    fn LockServer(&self, _: BOOL) -> Result<()> {
        // The resident app owns the lifetime independently of the Explorer client.
        Ok(())
    }
}

#[implement(IExecuteCommand, IObjectWithSelection, Agile = false)]
struct Command {
    submit: Submit,
    items: RefCell<Option<IShellItemArray>>,
}

impl IObjectWithSelection_Impl for Command_Impl {
    fn SetSelection(&self, items: Ref<'_, IShellItemArray>) -> Result<()> {
        self.items.replace(items.as_ref().cloned());
        Ok(())
    }

    fn GetSelection(&self, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if iid.is_null() || out.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: COM supplies both pointers. QueryInterface writes one owned reference.
        unsafe {
            out.write(std::ptr::null_mut());
            let items = self.items.borrow().clone().ok_or(E_FAIL)?;
            items.query(iid, out).ok()
        }
    }
}

impl IExecuteCommand_Impl for Command_Impl {
    fn SetKeyState(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn SetParameters(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn SetPosition(&self, _: &POINT) -> Result<()> {
        Ok(())
    }
    fn SetShowWindow(&self, _: i32) -> Result<()> {
        Ok(())
    }
    fn SetNoShowUI(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
    fn SetDirectory(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn Execute(&self) -> Result<()> {
        // Consume before calling the Shell so reentrancy cannot submit the same list twice.
        let items = self.items.take().ok_or(E_FAIL)?;
        if (self.submit)(selection(&items).unwrap_or(Selection::Unavailable)) {
            Ok(())
        } else {
            Err(E_FAIL.into())
        }
    }
}

fn selection(items: &IShellItemArray) -> Result<Selection> {
    // SAFETY: The array and all returned items stay in the calling apartment.
    // Every allocated path is copied and freed even when UTF-16 conversion fails.
    unsafe {
        let count = items.GetCount()?;
        if !(1..=128).contains(&count) {
            return Ok(Selection::Count);
        }
        let mut paths = Vec::with_capacity(count as usize);
        for index in 0..count {
            let name = items.GetItemAt(index)?.GetDisplayName(SIGDN_FILESYSPATH)?;
            if name.is_null() {
                return Err(E_POINTER.into());
            }
            let path = name.to_string();
            CoTaskMemFree(Some(name.0.cast()));
            paths.push(PathBuf::from(path?));
        }
        Ok(Selection::Files(paths))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::{
        Win32::UI::Shell::{SHCreateShellItemArrayFromIDLists, SHParseDisplayName},
        core::HSTRING,
    };

    #[test]
    fn a_shell_selection_is_consumed_once_and_never_truncated() -> Result<()> {
        crate::dialog::with_shell(|| {
            let received = Rc::new(RefCell::new(Vec::new()));
            let destination = received.clone();
            let factory: IClassFactory = Factory(Rc::new(move |selection| {
                destination.borrow_mut().push(selection);
                true
            }))
            .into();
            let exe = std::env::current_exe().unwrap();
            let path = HSTRING::from(exe.to_str().unwrap());
            let mut item = std::ptr::null_mut();
            // SAFETY: The test uses the real Shell in one initialized apartment. All arrays
            // copy the same absolute PIDL, which remains live until after the last call.
            unsafe {
                SHParseDisplayName(&path, None, &mut item, 0, None)?;
                for count in [1, 2, 16, 101, 128, 129] {
                    let array = SHCreateShellItemArrayFromIDLists(&vec![item.cast_const(); count])?;
                    let command: IExecuteCommand = factory.CreateInstance(None)?;
                    let selection: IObjectWithSelection = command.cast()?;
                    selection.SetSelection(&array)?;
                    command.Execute()?;
                    assert!(command.Execute().is_err());
                    assert_eq!(received.borrow().len(), 1);
                    let value = received.borrow_mut().pop().unwrap();
                    if count <= 128 {
                        assert_eq!(value, Selection::Files(vec![exe.clone(); count]));
                    } else {
                        assert_eq!(value, Selection::Count);
                    }
                }
                CoTaskMemFree(Some(item.cast()));
            }
            Ok(())
        })?
    }
}
