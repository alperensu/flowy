//! Whether the operating system is saving battery (background measuring waits then).

pub(crate) fn battery_saver() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
        // SAFETY: a struct of plain integers that the call fills.
        unsafe {
            let mut status: SYSTEM_POWER_STATUS = std::mem::zeroed();
            GetSystemPowerStatus(&mut status) != 0 && status.SystemStatusFlag == 1
        }
    }
    #[cfg(target_os = "android")]
    {
        crate::android_platform::platform().is_some_and(|p| p.power_saving())
    }
    // Linux and macOS: not read; the game mode and the preset still apply.
    #[cfg(not(any(windows, target_os = "android")))]
    {
        false
    }
}
