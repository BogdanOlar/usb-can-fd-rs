//! Windows: keeps AutoPlay from reacting (e.g. opening an Explorer window) when the boot ROM's drive appears, while
//! the tool runs. The documented way for a program: an `IQueryCancelAutoPlay` object in the Running Object Table,
//! which Windows asks before any AutoPlay action. Nothing is changed in the user's settings, and the registration
//! ends with the process.

use windows::Win32::Foundation::S_FALSE;
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CreateClassMoniker, GetRunningObjectTable, IRunningObjectTable,
    ROTFLAGS_REGISTRATIONKEEPSALIVE,
};
use windows::Win32::UI::Shell::{IQueryCancelAutoPlay, IQueryCancelAutoPlay_Impl};
use windows::core::{GUID, IUnknown, Interface, PCWSTR, Result, implement};

/// `CLSID_QueryCancelAutoPlay` (shobjidl.h): the moniker AutoPlay looks up in the Running Object Table.
const CLSID_QUERY_CANCEL_AUTOPLAY: GUID = GUID::from_u128(0x331f1768_05a9_4ddd_b86e_dae34ddc998a);

#[implement(IQueryCancelAutoPlay)]
struct CancelAll;

impl IQueryCancelAutoPlay_Impl for CancelAll_Impl {
    fn AllowAutoPlay(&self, _path: &PCWSTR, _content: u32, _label: &PCWSTR, _serial: u32) -> Result<()> {
        // S_FALSE: don't run AutoPlay for this drive.
        Err(S_FALSE.into())
    }
}

/// While alive, AutoPlay does nothing for drives that appear (any drive: the tool runs only briefly).
pub struct Blocker {
    rot: IRunningObjectTable,
    cookie: u32,
}

impl Drop for Blocker {
    fn drop(&mut self) {
        let _ = unsafe { self.rot.Revoke(self.cookie) };
    }
}

/// Registers the blocker. An error only means AutoPlay may react as usual.
pub fn block() -> Result<Blocker> {
    unsafe {
        // AutoPlay calls in on COM's own threads: the multithreaded apartment needs no message loop here.
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let rot = GetRunningObjectTable(0)?;
        let moniker = CreateClassMoniker(&CLSID_QUERY_CANCEL_AUTOPLAY)?;
        let object: IUnknown = IQueryCancelAutoPlay::from(CancelAll).cast()?;
        let cookie = rot.Register(ROTFLAGS_REGISTRATIONKEEPSALIVE, &object, &moniker)?;
        Ok(Blocker { rot, cookie })
    }
}
