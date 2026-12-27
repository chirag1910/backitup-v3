//! Single-use COM local server implementing the `DelegateExecute` contract.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::{CLASS_E_NOAGGREGATION, E_FAIL, E_NOTIMPL, E_POINTER, POINT};
use windows::Win32::System::Com::StructuredStorage::IPropertyBag;
use windows::Win32::System::Com::{
    CoInitializeEx, CoRegisterClassObject, CoRevokeClassObject, CoTaskMemFree, CoUninitialize,
    IClassFactory, IClassFactory_Impl, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
    REGCLS_SINGLEUSE,
};
use windows::Win32::UI::Shell::{
    IExecuteCommand, IExecuteCommand_Impl, IInitializeCommand, IInitializeCommand_Impl,
    IObjectWithSelection, IObjectWithSelection_Impl, IShellItemArray, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, SetTimer, TranslateMessage, MSG, WM_TIMER,
};
use windows_core::{implement, IUnknown, Interface, Ref, BOOL, GUID, PCWSTR};

use crate::{action_for_verb, write_request, ShellAction};

/// Must match `CLSID_TEXT`.
const CLSID: GUID = GUID::from_u128(0x7C3B9E52_4A1D_4F6B_9B2E_8D51C0A7E3F4);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Give up if Explorer never completes the invocation.
const IDLE_TIMEOUT_MS: u32 = 25_000;
/// Let the `Execute` reply and releases drain before exiting.
const DRAIN_MS: u32 = 500;

#[implement(IExecuteCommand, IObjectWithSelection, IInitializeCommand)]
struct Verb {
    data_dir: PathBuf,
    gui_exe: PathBuf,
    action: Cell<Option<ShellAction>>,
    selection: RefCell<Option<IShellItemArray>>,
}

impl IInitializeCommand_Impl for Verb_Impl {
    fn Initialize(&self, name: &PCWSTR, _bag: Ref<IPropertyBag>) -> windows_core::Result<()> {
        if !name.is_null() {
            // SAFETY: COM passes a NUL-terminated string valid for this call.
            let name = unsafe { name.to_string() }.unwrap_or_default();
            self.action.set(action_for_verb(&name));
        }
        Ok(())
    }
}

impl IObjectWithSelection_Impl for Verb_Impl {
    fn SetSelection(&self, items: Ref<IShellItemArray>) -> windows_core::Result<()> {
        *self.selection.borrow_mut() = items.cloned();
        Ok(())
    }

    fn GetSelection(&self, riid: *const GUID, ppv: *mut *mut c_void) -> windows_core::Result<()> {
        if riid.is_null() || ppv.is_null() {
            return Err(E_POINTER.into());
        }
        match self.selection.borrow().as_ref() {
            // SAFETY: both pointers were checked and come from the caller.
            Some(items) => unsafe { items.query(riid, ppv).ok() },
            None => Err(E_FAIL.into()),
        }
    }
}

impl IExecuteCommand_Impl for Verb_Impl {
    fn SetKeyState(&self, _state: u32) -> windows_core::Result<()> {
        Ok(())
    }
    fn SetParameters(&self, _parameters: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }
    fn SetPosition(&self, _point: &POINT) -> windows_core::Result<()> {
        Ok(())
    }
    fn SetShowWindow(&self, _show: i32) -> windows_core::Result<()> {
        Ok(())
    }
    fn SetNoShowUI(&self, _no_ui: BOOL) -> windows_core::Result<()> {
        Ok(())
    }
    fn SetDirectory(&self, _directory: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }

    fn Execute(&self) -> windows_core::Result<()> {
        let result = self.dispatch();
        // SAFETY: a thread timer with no callback only posts WM_TIMER to us.
        unsafe { SetTimer(None, 0, DRAIN_MS, None) };
        result
    }
}

impl Verb {
    fn dispatch(&self) -> windows_core::Result<()> {
        let action = self.action.get().ok_or(E_NOTIMPL)?;
        let selection = self.selection.borrow();
        let paths = selected_paths(selection.as_ref().ok_or(E_FAIL)?)?;
        if paths.is_empty() {
            return Ok(());
        }
        write_request(&self.data_dir, action, paths).map_err(|_| E_FAIL)?;
        Command::new(&self.gui_exe)
            .arg("--data-dir")
            .arg(&self.data_dir)
            .arg("ui")
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|_| E_FAIL)?;
        Ok(())
    }
}

/// File-system paths of the selection, without case-insensitive duplicates.
fn selected_paths(items: &IShellItemArray) -> windows_core::Result<Vec<PathBuf>> {
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    // SAFETY: the array is a live COM object; each returned string is freed once.
    unsafe {
        for index in 0..items.GetCount()? {
            let item = items.GetItemAt(index)?;
            // Virtual items (phones, Control Panel) have no file-system path.
            let Ok(raw) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
                continue;
            };
            let text = raw.to_string();
            CoTaskMemFree(Some(raw.0 as *const c_void));
            let Ok(text) = text else {
                continue;
            };
            if seen.insert(text.to_lowercase()) {
                paths.push(PathBuf::from(text));
            }
        }
    }
    Ok(paths)
}

#[implement(IClassFactory)]
struct Factory {
    data_dir: PathBuf,
    gui_exe: PathBuf,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        riid: *const GUID,
        object: *mut *mut c_void,
    ) -> windows_core::Result<()> {
        if riid.is_null() || object.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: `object` was checked for null above.
        unsafe { *object = std::ptr::null_mut() };
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let verb: IUnknown = Verb {
            data_dir: self.data_dir.clone(),
            gui_exe: self.gui_exe.clone(),
            action: Cell::new(None),
            selection: RefCell::new(None),
        }
        .into();
        // SAFETY: both pointers were checked and come from COM.
        unsafe { verb.query(riid, object).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> windows_core::Result<()> {
        Ok(())
    }
}

pub(crate) fn serve(data_dir: &Path, gui_exe: &Path) -> i32 {
    // SAFETY: COM is initialised and torn down on this thread only, and the
    // class object is revoked before CoUninitialize.
    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return 1;
        }
        let factory: IClassFactory = Factory {
            data_dir: data_dir.to_path_buf(),
            gui_exe: gui_exe.to_path_buf(),
        }
        .into();
        let code =
            match CoRegisterClassObject(&CLSID, &factory, CLSCTX_LOCAL_SERVER, REGCLS_SINGLEUSE) {
                Ok(cookie) => {
                    SetTimer(None, 0, IDLE_TIMEOUT_MS, None);
                    let mut message = MSG::default();
                    while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                        if message.message == WM_TIMER && message.hwnd.is_invalid() {
                            break;
                        }
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                    let _ = CoRevokeClassObject(cookie);
                    0
                }
                Err(_) => 1,
            };
        drop(factory);
        CoUninitialize();
        code
    }
}
