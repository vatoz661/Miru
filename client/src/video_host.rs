use eframe::egui;

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::ptr;

    pub type HWND = isize;
    pub type HMENU = isize;
    pub type HINSTANCE = isize;

    pub const GWL_STYLE: i32 = -16;
    pub const WS_CHILD: u32 = 0x4000_0000;
    pub const WS_CLIPSIBLINGS: u32 = 0x0400_0000;
    pub const WS_CLIPCHILDREN: isize = 0x0200_0000;
    pub const SS_BLACKRECT: u32 = 0x0000_0004;
    pub const SW_HIDE: i32 = 0;
    pub const SW_SHOWNOACTIVATE: i32 = 4;

    #[repr(C)]
    pub struct POINT {
        pub x: i32,
        pub y: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            hwnd_parent: HWND,
            h_menu: HMENU,
            h_instance: HINSTANCE,
            lp_param: *mut c_void,
        ) -> HWND;
        pub fn DestroyWindow(hwnd: HWND) -> i32;
        pub fn MoveWindow(hwnd: HWND, x: i32, y: i32, w: i32, h: i32, repaint: i32) -> i32;
        pub fn ShowWindow(hwnd: HWND, n_cmd_show: i32) -> i32;
        pub fn GetWindowLongPtrW(hwnd: HWND, n_index: i32) -> isize;
        pub fn SetWindowLongPtrW(hwnd: HWND, n_index: i32, dw_new_long: isize) -> isize;
        pub fn GetCursorPos(lp_point: *mut POINT) -> i32;
    }

    pub fn cursor_pos() -> Option<(i32, i32)> {
        let mut pt = POINT { x: 0, y: 0 };
        unsafe {
            if GetCursorPos(&mut pt) != 0 {
                Some((pt.x, pt.y))
            } else {
                None
            }
        }
    }

    pub fn create_child_video_hwnd(parent: HWND) -> Option<HWND> {
        unsafe {
            // Ana pencereye WS_CLIPCHILDREN ekleyerek OpenGL egui çiziminin video alanını titretmesini önle
            let style = GetWindowLongPtrW(parent, GWL_STYLE);
            if (style & WS_CLIPCHILDREN) == 0 {
                SetWindowLongPtrW(parent, GWL_STYLE, style | WS_CLIPCHILDREN);
            }

            let class_name: Vec<u16> = "STATIC".encode_utf16().chain(Some(0)).collect();
            let title: Vec<u16> = "IzlemeVideoHost".encode_utf16().chain(Some(0)).collect();

            let child = CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_CHILD | WS_CLIPSIBLINGS | SS_BLACKRECT,
                0,
                0,
                1,
                1,
                parent,
                0,
                0,
                ptr::null_mut(),
            );

            if child == 0 {
                None
            } else {
                Some(child)
            }
        }
    }
}

/// Tam ekranda gömülü `mpv` yüzeyi üzerindeki fare hareketlerini de algılayabilmek için ekran imleç konumu.
pub fn global_cursor_pos() -> Option<(i32, i32)> {
    #[cfg(windows)]
    {
        win32::cursor_pos()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// `Izleme.exe` ana penceresinin içine yerleşen native Win32 video barındırıcı (mpv.exe `--wid` hedefi).
pub struct VideoHost {
    child_hwnd: Option<i64>,
    last_rect: (i32, i32, i32, i32),
    visible: bool,
}

impl Default for VideoHost {
    fn default() -> Self {
        Self {
            child_hwnd: None,
            last_rect: (0, 0, 0, 0),
            visible: false,
        }
    }
}

impl VideoHost {
    /// Ana `eframe` penceresinin HWND'sinden bir kez child video penceresi oluşturur.
    pub fn ensure_created(&mut self, frame: &eframe::Frame) -> Option<i64> {
        if self.child_hwnd.is_some() {
            return self.child_hwnd;
        }

        #[cfg(windows)]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(handle) = frame.window_handle() {
                if let RawWindowHandle::Win32(win32_handle) = handle.as_raw() {
                    let parent = win32_handle.hwnd.get();
                    if let Some(child) = win32::create_child_video_hwnd(parent) {
                        self.child_hwnd = Some(child as i64);
                    }
                }
            }
        }

        let _ = frame;
        self.child_hwnd
    }

    pub fn wid(&self) -> Option<i64> {
        self.child_hwnd
    }

    /// Child video penceresinin boyutunu/konumunu ve görünürlüğünü `egui` video alanıyla birebir senkronize eder.
    pub fn sync_rect(&mut self, rect: egui::Rect, pixels_per_point: f32, should_show: bool) {
        #[cfg(windows)]
        {
            let Some(hwnd) = self.child_hwnd else {
                return;
            };
            let hwnd = hwnd as win32::HWND;

            if should_show {
                let x = (rect.min.x * pixels_per_point).round() as i32;
                let y = (rect.min.y * pixels_per_point).round() as i32;
                let w = (rect.width() * pixels_per_point).round().max(1.0) as i32;
                let h = (rect.height() * pixels_per_point).round().max(1.0) as i32;
                let new_rect = (x, y, w, h);

                if new_rect != self.last_rect {
                    self.last_rect = new_rect;
                    unsafe {
                        win32::MoveWindow(hwnd, x, y, w, h, 1);
                    }
                }
                if !self.visible {
                    self.visible = true;
                    unsafe {
                        win32::ShowWindow(hwnd, win32::SW_SHOWNOACTIVATE);
                    }
                }
            } else if self.visible {
                self.visible = false;
                unsafe {
                    win32::ShowWindow(hwnd, win32::SW_HIDE);
                }
            }
        }

        #[cfg(not(windows))]
        {
            let _ = (rect, pixels_per_point, should_show);
        }
    }

    pub fn hide(&mut self) {
        self.sync_rect(egui::Rect::NOTHING, 1.0, false);
    }
}

impl Drop for VideoHost {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(hwnd) = self.child_hwnd.take() {
            unsafe {
                win32::DestroyWindow(hwnd as win32::HWND);
            }
        }
    }
}
