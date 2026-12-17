// SPDX-License-Identifier: MIT

use std::cell::UnsafeCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

use super::{
    PAM_SUCCESS, PamAuthResult, SecretBuffer, is_valid_single_filename, map_pam_status,
    zeroize_bytes,
};

const PAM_BUF_ERR: c_int = 5;
const PAM_CONV_ERR: c_int = 19;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;
const PAM_MAX_NUM_MSG: c_int = 32;

#[repr(C)]
struct PamHandle {
    _opaque: [u8; 0],
}

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

type PamConvFn = unsafe extern "C" fn(
    num_msg: c_int,
    msg: *mut *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int;

#[repr(C)]
struct PamConv {
    conv: Option<PamConvFn>,
    appdata_ptr: *mut c_void,
}

#[expect(
    unsafe_code,
    reason = "linking libpam for native Linux session lock authentication"
)]
#[link(name = "pam")]
unsafe extern "C" {
    fn pam_start(
        service_name: *const c_char,
        user: *const c_char,
        pam_conversation: *const PamConv,
        pamh: *mut *mut PamHandle,
    ) -> c_int;
    fn pam_authenticate(pamh: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_acct_mgmt(pamh: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_end(pamh: *mut PamHandle, pam_status: c_int) -> c_int;
    fn pam_strerror(pamh: *mut PamHandle, errnum: c_int) -> *const c_char;
}

struct ConvData {
    username: Vec<u8>,
    password: SecretBuffer,
    error_messages: Vec<String>,
    info_messages: Vec<String>,
}

impl Drop for ConvData {
    fn drop(&mut self) {
        self.password.clear();
    }
}

/// Zeroizes `ConvData::password` strictly through `UnsafeCell::get` while `PamHandle` is still
/// live so `appdata_ptr` provenance stays valid for subsequent PAM calls (`pam_acct_mgmt`,
/// `pam_end`).
#[expect(
    unsafe_code,
    reason = "mutating UnsafeCell<ConvData> between synchronous libpam calls preserves appdata_ptr provenance"
)]
fn clear_conv_password(conv_data: &UnsafeCell<ConvData>) {
    // SAFETY: No PAM call is concurrently executing on this thread, and `conv_data.get()`
    // points to an initialized `ConvData` whose interior mutability is mediated by
    // `UnsafeCell`. The mutable reference ends before this helper returns.
    let data = unsafe { &mut *conv_data.get() };
    data.password.clear();
}

struct PamHandleGuard {
    handle: *mut PamHandle,
    last_status: c_int,
}

impl Drop for PamHandleGuard {
    #[expect(
        unsafe_code,
        reason = "pam_end releases the native libpam session handle"
    )]
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was initialized by a successful `pam_start` call and is
            // ended exactly once here.
            let _ = unsafe { pam_end(self.handle, self.last_status) };
            self.handle = ptr::null_mut();
        }
    }
}

/// RAII guard for the `libc::calloc`-allocated `PamResponse` array inside `pam_conv_callback`.
///
/// Zeroizes and frees any allocated response strings on both early error returns and panic
/// unwinds unless explicitly disarmed via [`Self::into_raw`] right before handing ownership to
/// Linux-PAM.
struct RespArrayGuard {
    ptr: *mut PamResponse,
    count: usize,
}

impl RespArrayGuard {
    fn as_ptr(&self) -> *mut PamResponse {
        self.ptr
    }

    fn into_raw(mut self) -> *mut PamResponse {
        let raw = self.ptr;
        self.ptr = ptr::null_mut();
        self.count = 0;
        raw
    }
}

impl Drop for RespArrayGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            free_partial_responses(self.ptr, self.count);
            self.ptr = ptr::null_mut();
            self.count = 0;
        }
    }
}

/// Allocates a NUL-terminated C string via `libc::malloc` because Linux-PAM frees
/// `pam_response.resp` with C `free()`.
#[expect(
    unsafe_code,
    reason = "PAM contract requires response strings to be heap-allocated with C malloc/calloc"
)]
fn alloc_c_bytes(bytes: &[u8]) -> Option<*mut c_char> {
    let len = bytes.len();
    let alloc_len = len.checked_add(1)?;
    // SAFETY: `alloc_len` is non-zero (`len + 1`).
    let raw = unsafe { libc::malloc(alloc_len) }.cast::<u8>();
    if raw.is_null() {
        return None;
    }
    if len > 0 {
        // SAFETY: `bytes.as_ptr()` is valid for `len` bytes and `raw` is a fresh non-overlapping
        // allocation of size `len + 1`.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), raw, len) };
    }
    // SAFETY: `raw.add(len)` is within the `len + 1` allocation.
    let nul_slot = unsafe { raw.add(len) };
    // SAFETY: `nul_slot` is a valid aligned writable pointer to the trailing NUL byte.
    unsafe { ptr::write(nul_slot, 0u8) };
    Some(raw.cast::<c_char>())
}

/// Zeroizes and frees any partially constructed `PamResponse` array on conversation failure.
#[expect(
    unsafe_code,
    reason = "cleaning up C malloc/calloc buffers allocated inside pam_conv on error"
)]
fn free_partial_responses(responses: *mut PamResponse, count: usize) {
    if responses.is_null() {
        return;
    }
    for idx in 0..count {
        // SAFETY: `idx < count` is within the allocated `PamResponse` array.
        let slot = unsafe { responses.add(idx) };
        // SAFETY: `slot` points to an initialized `PamResponse` element.
        let resp_ptr = unsafe { (*slot).resp };
        if !resp_ptr.is_null() {
            // SAFETY: `resp_ptr` is a valid NUL-terminated C string allocated by `alloc_c_bytes`.
            let len = unsafe { libc::strlen(resp_ptr) };
            if len > 0 {
                // SAFETY: `resp_ptr` is valid for `len` writable bytes.
                let slice = unsafe { std::slice::from_raw_parts_mut(resp_ptr.cast::<u8>(), len) };
                zeroize_bytes(slice);
            }
            // SAFETY: `resp_ptr` was allocated by `libc::malloc`.
            unsafe { libc::free(resp_ptr.cast::<c_void>()) };
        }
    }
    // SAFETY: `responses` was allocated by `libc::calloc`.
    unsafe { libc::free(responses.cast::<c_void>()) };
}

impl RespArrayGuard {
    /// # Safety
    /// `msg` must contain `self.count` pointers to valid PAM messages or null.
    #[expect(
        unsafe_code,
        reason = "pair PAM message pointers with fresh response slots"
    )]
    unsafe fn fill(
        &mut self,
        msg: *mut *const PamMessage,
        conv_data: &mut ConvData,
    ) -> Result<(), c_int> {
        for idx in 0..self.count {
            // SAFETY: `msg` points to an array of `count` `*const PamMessage` pointers.
            let msg_ptr_slot = unsafe { msg.add(idx) };
            // SAFETY: `msg_ptr_slot` is within the `count`-element array provided by libpam.
            let msg_ptr = unsafe { *msg_ptr_slot };
            if msg_ptr.is_null() {
                return Err(PAM_CONV_ERR);
            }
            // SAFETY: `msg_ptr` is non-null and valid per the Linux-PAM conversation contract.
            let pam_msg = unsafe { &*msg_ptr };
            // SAFETY: `idx < self.count` is within the response allocation.
            let resp_slot = unsafe { self.as_ptr().add(idx) };
            // SAFETY: this guard exclusively owns each zero-initialized response slot.
            let slot = unsafe { &mut *resp_slot };

            // SAFETY: libpam supplies valid message text for the duration of the callback.
            unsafe { answer_message(conv_data, pam_msg, slot) }?;
        }

        Ok(())
    }
}

/// # Safety
/// The message and any non-null text must be valid for this PAM callback.
#[expect(unsafe_code, reason = "PAM supplies NUL-terminated message text")]
unsafe fn answer_message(
    data: &mut ConvData,
    msg: &PamMessage,
    slot: &mut PamResponse,
) -> Result<(), c_int> {
    match msg.msg_style {
        PAM_PROMPT_ECHO_OFF => {
            slot.resp = alloc_c_bytes(data.password.as_bytes()).ok_or(PAM_BUF_ERR)?
        }
        PAM_PROMPT_ECHO_ON => slot.resp = alloc_c_bytes(&data.username).ok_or(PAM_BUF_ERR)?,
        PAM_ERROR_MSG | PAM_TEXT_INFO => {
            let messages = if msg.msg_style == PAM_ERROR_MSG {
                &mut data.error_messages
            } else {
                &mut data.info_messages
            };
            if msg.msg.is_null() {
                return Ok(());
            }
            // SAFETY: the caller guarantees valid non-null PAM text.
            let text = unsafe { CStr::from_ptr(msg.msg) }
                .to_string_lossy()
                .trim()
                .to_owned();
            if !text.is_empty() {
                messages.push(text);
            }
        }
        _ => return Err(PAM_CONV_ERR),
    }
    Ok(())
}

fn message_count(num_msg: c_int) -> Option<usize> {
    if num_msg <= 0 || num_msg > PAM_MAX_NUM_MSG {
        return None;
    }
    usize::try_from(num_msg).ok().filter(|&count| count != 0)
}

#[expect(
    unsafe_code,
    reason = "Linux-PAM invokes an extern C conversation callback with raw pointers"
)]
unsafe extern "C" fn pam_conv_callback(
    num_msg: c_int,
    msg: *mut *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int {
    let outcome = std::panic::catch_unwind(|| {
        if resp.is_null() {
            return PAM_CONV_ERR;
        }
        // SAFETY: `resp` is a non-null out-pointer provided by libpam; initialize it to null
        // immediately so libpam never observes an uninitialized pointer on any error or unwind
        // path.
        unsafe {
            *resp = ptr::null_mut();
        }

        let Some(count) = message_count(num_msg) else {
            return PAM_CONV_ERR;
        };
        if msg.is_null() || appdata_ptr.is_null() {
            return PAM_CONV_ERR;
        }

        // SAFETY: `appdata_ptr` was derived from `UnsafeCell<ConvData>::get()` on the stack of
        // `authenticate`, outlives the PAM handle, and PAM invokes `conv` synchronously with
        // exclusive access on this thread.
        let conv_data = unsafe { &mut *appdata_ptr.cast::<ConvData>() };

        // SAFETY: `count > 0` and `size_of::<PamResponse>() > 0`.
        let raw_resp_array = unsafe { libc::calloc(count, std::mem::size_of::<PamResponse>()) }
            .cast::<PamResponse>();
        if raw_resp_array.is_null() {
            return PAM_BUF_ERR;
        }
        let mut resp_guard = RespArrayGuard {
            ptr: raw_resp_array,
            count,
        };

        // SAFETY: libpam supplies an array of `count` message pointers for this callback.
        if let Err(status) = unsafe { resp_guard.fill(msg, conv_data) } {
            return status;
        }

        let finalized = resp_guard.into_raw();
        // SAFETY: `resp` is a non-null out-pointer provided by libpam.
        unsafe {
            *resp = finalized;
        }
        PAM_SUCCESS
    });

    outcome.unwrap_or(PAM_CONV_ERR)
}

#[expect(
    unsafe_code,
    reason = "pam_strerror returns a static/handle-owned C string describing a PAM error code"
)]
fn pam_error_string(handle: *mut PamHandle, status: c_int) -> String {
    // SAFETY: `pam_strerror` accepts either a valid `PamHandle` or null.
    let ptr = unsafe { pam_strerror(handle, status) };
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: `ptr` is non-null and NUL-terminated per libpam contract.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

fn validate_inputs(
    service: &str,
    username: &str,
    password: &[u8],
) -> Result<(CString, CString), PamAuthResult> {
    if !is_valid_single_filename(service) {
        return Err(PamAuthResult::Error("invalid PAM service name".to_owned()));
    }
    if username.is_empty() || username.contains('\0') {
        return Err(PamAuthResult::Error("invalid username".to_owned()));
    }
    if password.contains(&0u8) {
        return Err(PamAuthResult::Denied {
            message: "Authentication failed".to_owned(),
        });
    }

    let Ok(c_service) = CString::new(service) else {
        return Err(PamAuthResult::Error("invalid PAM service name".to_owned()));
    };
    let Ok(c_username) = CString::new(username) else {
        return Err(PamAuthResult::Error("invalid username".to_owned()));
    };

    Ok((c_service, c_username))
}

#[expect(
    unsafe_code,
    reason = "authenticate and check account on a live PAM handle"
)]
fn check_account(guard: &mut PamHandleGuard, conv_data: &UnsafeCell<ConvData>) -> c_int {
    // SAFETY: `guard.handle` is a valid active PAM handle and `conv_data` is pinned on stack
    // inside `UnsafeCell`.
    let auth_rc = unsafe { pam_authenticate(guard.handle, 0) };
    guard.last_status = auth_rc;

    // Immediately zeroize our copy of the password through `UnsafeCell::get()` as soon as
    // `pam_authenticate` returns, before running `pam_acct_mgmt` or `pam_end`.
    clear_conv_password(conv_data);

    if auth_rc != PAM_SUCCESS {
        return auth_rc;
    }
    // SAFETY: `guard.handle` is valid and `pam_authenticate` succeeded.
    let acct_rc = unsafe { pam_acct_mgmt(guard.handle, 0) };
    guard.last_status = acct_rc;
    acct_rc
}

#[expect(unsafe_code, reason = "invoking libpam pam_start and pam_end")]
pub(super) fn authenticate(service: &str, username: &str, password: &[u8]) -> PamAuthResult {
    let (c_service, c_username) = match validate_inputs(service, username, password) {
        Ok(names) => names,
        Err(result) => return result,
    };
    let conv_data = UnsafeCell::new(ConvData {
        username: username.as_bytes().to_vec(),
        password: SecretBuffer::from_bytes(password),
        error_messages: Vec::new(),
        info_messages: Vec::new(),
    });

    let conv = PamConv {
        conv: Some(pam_conv_callback),
        appdata_ptr: conv_data.get().cast::<c_void>(),
    };

    let mut raw_handle: *mut PamHandle = ptr::null_mut();
    // SAFETY: `c_service`, `c_username`, `conv`, and `raw_handle` are all valid pointers for
    // the duration of `pam_start`, and `conv_data` is declared before `guard` so it outlives
    // `pam_end`.
    let start_rc = unsafe {
        pam_start(
            c_service.as_ptr(),
            c_username.as_ptr(),
            &raw const conv,
            &raw mut raw_handle,
        )
    };

    if start_rc != PAM_SUCCESS {
        clear_conv_password(&conv_data);
        let err_str = pam_error_string(raw_handle, start_rc);
        if !raw_handle.is_null() {
            // SAFETY: `raw_handle` was populated by `pam_start` and must be ended before
            // consuming `conv_data`.
            let _ = unsafe { pam_end(raw_handle, start_rc) };
        }
        let conv_data = conv_data.into_inner();
        return map_pam_status(
            start_rc,
            &conv_data.error_messages,
            &conv_data.info_messages,
            &err_str,
        );
    }

    if raw_handle.is_null() {
        clear_conv_password(&conv_data);
        return PamAuthResult::Error("pam_start returned a null handle".to_owned());
    }

    let mut guard = PamHandleGuard {
        handle: raw_handle,
        last_status: start_rc,
    };

    let status = check_account(&mut guard, &conv_data);
    let err_str = if status == PAM_SUCCESS {
        String::new()
    } else {
        pam_error_string(guard.handle, status)
    };
    drop(guard);
    let conv_data = conv_data.into_inner();
    map_pam_status(
        status,
        &conv_data.error_messages,
        &conv_data.info_messages,
        &err_str,
    )
}
