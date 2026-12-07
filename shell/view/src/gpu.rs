use std::{
    ffi::{CString, c_int, c_void},
    fs::{self, File},
    io,
    os::fd::AsRawFd,
    ptr,
};

const GBM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
const GBM_BO_USE_RENDERING: u32 = 1 << 2;

#[link(name = "gbm")]
unsafe extern "C" {
    fn gbm_create_device(fd: c_int) -> *mut c_void;
    fn gbm_device_destroy(device: *mut c_void);
    fn gbm_bo_create(device: *mut c_void, width: u32, height: u32, format: u32, flags: u32) -> *mut c_void;
    fn gbm_bo_destroy(bo: *mut c_void);
}

const EGL_PLATFORM_GBM_KHR: u32 = 0x31d7;
const EGL_OPENGL_ES_API: u32 = 0x30a0;
const EGL_CONTEXT_MAJOR_VERSION: i32 = 0x3098;
const EGL_NONE: i32 = 0x3038;

#[link(name = "EGL")]
unsafe extern "C" {
    fn eglGetPlatformDisplay(platform: u32, native: *mut c_void, attributes: *const isize) -> *mut c_void;
    fn eglInitialize(display: *mut c_void, major: *mut i32, minor: *mut i32) -> u32;
    fn eglBindAPI(api: u32) -> u32;
    fn eglCreateContext(display: *mut c_void, config: *mut c_void, share: *mut c_void, attributes: *const i32) -> *mut c_void;
    fn eglMakeCurrent(display: *mut c_void, draw: *mut c_void, read: *mut c_void, context: *mut c_void) -> u32;
    fn eglDestroyContext(display: *mut c_void, context: *mut c_void) -> u32;
    fn eglTerminate(display: *mut c_void) -> u32;
}

pub fn usable() -> bool {
    if std::env::var_os("INNOS_SHELL_SOFTWARE").is_some() {
        return false;
    }
    let forced = std::env::var_os("INNOS_SHELL_GPU").is_some();
    let Ok(entries) = fs::read_dir("/dev/dri") else {
        return false;
    };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("renderD"))
        .filter(|e| forced || !virtual_gpu(&e.file_name().to_string_lossy()))
        .any(|e| File::options().read(true).write(true).open(e.path()).is_ok_and(|f| allocates(&f)))
}

// WebKit can't make a WebGL context on virtio-gpu, but its software path has WebGL through llvmpipe.
fn virtual_gpu(node: &str) -> bool {
    fs::read_link(format!("/sys/class/drm/{node}/device/driver"))
        .is_ok_and(|driver| driver.file_name().is_some_and(|name| name == "virtio_gpu" || name == "virtio-pci"))
}

fn allocates(node: &File) -> bool {
    unsafe {
        let device = gbm_create_device(node.as_raw_fd());
        if device.is_null() {
            return false;
        }
        let bo = gbm_bo_create(device, 64, 64, GBM_FORMAT_ARGB8888, GBM_BO_USE_RENDERING);
        let ok = !bo.is_null() && draws(device);
        if !bo.is_null() {
            gbm_bo_destroy(bo);
        }
        gbm_device_destroy(device);
        ok
    }
}

// WebGL 2 needs GLES 3; virtual GPUs without 3D can allocate buffers but not make one.
fn draws(device: *mut c_void) -> bool {
    unsafe {
        let display = eglGetPlatformDisplay(EGL_PLATFORM_GBM_KHR, device, ptr::null());
        if display.is_null() || eglInitialize(display, ptr::null_mut(), ptr::null_mut()) == 0 {
            return false;
        }
        let attributes = [EGL_CONTEXT_MAJOR_VERSION, 3, EGL_NONE];
        let context = if eglBindAPI(EGL_OPENGL_ES_API) == 0 {
            ptr::null_mut()
        } else {
            eglCreateContext(display, ptr::null_mut(), ptr::null_mut(), attributes.as_ptr())
        };
        let ok = !context.is_null() && eglMakeCurrent(display, ptr::null_mut(), ptr::null_mut(), context) != 0;
        if !context.is_null() {
            eglMakeCurrent(display, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            eglDestroyContext(display, context);
        }
        eglTerminate(display);
        ok
    }
}

pub fn hide() -> io::Result<()> {
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    check(unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) })?;
    fs::write("/proc/self/setgroups", "deny")?;
    fs::write("/proc/self/uid_map", format!("{uid} {uid} 1"))?;
    fs::write("/proc/self/gid_map", format!("{gid} {gid} 1"))?;
    let root = CString::new("/").unwrap();
    check(unsafe { libc::mount(ptr::null(), root.as_ptr(), ptr::null(), libc::MS_REC | libc::MS_PRIVATE, ptr::null()) })?;
    let (source, target) = (CString::new("tmpfs").unwrap(), CString::new("/dev/dri").unwrap());
    check(unsafe { libc::mount(source.as_ptr(), target.as_ptr(), source.as_ptr(), 0, ptr::null()) })
}

fn check(result: c_int) -> io::Result<()> {
    if result == -1 { Err(io::Error::last_os_error()) } else { Ok(()) }
}
