//! Standalone Win32 detection fixture. Compile with rustc, link its exe in an isolated library.
//! It displays its own window, minimizes after six seconds, then exits five seconds later.
#![windows_subsystem = "windows"]
use std::ffi::c_void;
use std::time::Duration;

#[link(name="user32")]
extern "system" {
    fn CreateWindowExW(ex:u32, class:*const u16, title:*const u16, style:u32,
        x:i32,y:i32,width:i32,height:i32,parent:usize,menu:usize,instance:usize,param:usize) -> usize;
    fn ShowWindow(hwnd:usize,cmd:i32)->i32;
    fn PeekMessageW(msg:*mut c_void,w:usize,min:u32,max:u32,remove:u32)->i32;
    fn DispatchMessageW(msg:*const c_void)->isize;
    fn IsWindow(w:usize)->i32;
    fn DestroyWindow(w:usize)->i32;
}

fn main(){
    let class:Vec<u16>="STATIC\0".encode_utf16().collect();
    let title:Vec<u16>="Hygger detection test - closes automatically\0".encode_utf16().collect();
    unsafe{
        let w=CreateWindowExW(0,class.as_ptr(),title.as_ptr(),0x10cf0000,200,200,470,100,0,0,0,0);
        assert_ne!(w,0);
        let mut msg=[0usize;12];
        for step in 0..110 {
            if IsWindow(w)==0{return;}
            if step==60 { ShowWindow(w,6); }
            while PeekMessageW(msg.as_mut_ptr().cast(),0,0,0,1)!=0 {
                DispatchMessageW(msg.as_ptr().cast());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        DestroyWindow(w);
    }
}
