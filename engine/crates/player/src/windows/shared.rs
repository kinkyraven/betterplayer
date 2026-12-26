use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::{DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIAdapter1, IDXGIDevice, IDXGIResource1};
use windows::core::{Interface, PCWSTR};

use super::egl::{D3dImage, Gpu};
use super::fruc;
use crate::frames::SHARED;

const PATTERN: [[u8; 3]; 2] = [[200, 40, 90], [30, 60, 160]];
const STEP: u8 = 30;

struct Texture {
    image: D3dImage,
    _tex: ID3D11Texture2D,
    handle: Handle,
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub struct SharedFrames {
    textures: Vec<Texture>,
    size: (u32, u32),
}

impl SharedFrames {
    pub fn new(gpu: Gpu, device: &ID3D11Device, size: (u32, u32)) -> Result<SharedFrames, String> {
        let texture = |i: usize| -> Result<Texture, String> {
            let tex = fruc::texture(device, size)?;
            let resource: IDXGIResource1 = tex.cast().map_err(|e| format!("shared frame: {e}"))?;
            let access = DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0;
            let handle = unsafe { resource.CreateSharedHandle(None, access, PCWSTR::null()) }.map_err(|e| format!("shared frame handle: {e}"))?;
            let handle = Handle(handle);
            let image = gpu.wrap_d3d11(&tex)?;
            pattern(&image, size, i as u8);
            Ok(Texture { image, _tex: tex, handle })
        };
        Ok(SharedFrames { textures: (0..SHARED).map(texture).collect::<Result<_, _>>()?, size })
    }

    pub fn handles(&self) -> Vec<usize> {
        self.textures.iter().map(|t| t.handle.0.0 as usize).collect()
    }

    pub fn draw(&self, fbo: u32, at: (u32, u32), index: usize) {
        let (to, (x, y), (w, h)) = (self.textures[index].image.fbo, (at.0 as i32, at.1 as i32), (self.size.0 as i32, self.size.1 as i32));
        unsafe {
            gl::Disable(gl::SCISSOR_TEST);
            gl::BindFramebuffer(gl::READ_FRAMEBUFFER, fbo);
            gl::BindFramebuffer(gl::DRAW_FRAMEBUFFER, to);
            gl::BlitFramebuffer(x, y, x + w, y + h, 0, 0, w, h, gl::COLOR_BUFFER_BIT, gl::NEAREST);
            gl::ColorMask(gl::FALSE, gl::FALSE, gl::FALSE, gl::TRUE);
            gl::ClearColor(0.0, 0.0, 0.0, 1.0);
            gl::Clear(gl::COLOR_BUFFER_BIT);
            gl::ColorMask(gl::TRUE, gl::TRUE, gl::TRUE, gl::TRUE);
            gl::ClearColor(0.0, 0.0, 0.0, 0.0);
            gl::BindFramebuffer(gl::FRAMEBUFFER, 0);
        }
    }
}

pub fn adapter(device: &ID3D11Device) -> Option<String> {
    let desc = unsafe { device.cast::<IDXGIDevice>().and_then(|d| d.GetAdapter()).and_then(|a| a.cast::<IDXGIAdapter1>()).and_then(|a| a.GetDesc1()) }.ok()?;
    let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
    let name = format!("{} (0x{:08X})", String::from_utf16_lossy(&desc.Description[..end]), desc.DeviceId);
    (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0).then_some(name)
}

fn pattern(image: &D3dImage, (w, h): (u32, u32), index: u8) {
    unsafe {
        gl::BindFramebuffer(gl::FRAMEBUFFER, image.fbo);
        gl::Enable(gl::SCISSOR_TEST);
        for (half, [r, g, b]) in PATTERN.into_iter().enumerate() {
            let y = half as i32 * (h / 2) as i32;
            gl::Scissor(0, y, w as i32, h as i32);
            gl::ClearColor(r as f32 / 255.0, (g + index * STEP) as f32 / 255.0, b as f32 / 255.0, 1.0);
            gl::Clear(gl::COLOR_BUFFER_BIT);
        }
        gl::Disable(gl::SCISSOR_TEST);
        gl::ClearColor(0.0, 0.0, 0.0, 0.0);
        gl::BindFramebuffer(gl::FRAMEBUFFER, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
    use windows::Win32::Graphics::Direct3D11::{D3D11_SDK_VERSION, D3D11CreateDevice};

    #[test]
    fn the_software_renderer_has_no_name() {
        let mut device = None;
        unsafe { D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, Default::default(), Default::default(), None, D3D11_SDK_VERSION, Some(&mut device), None, None) }.unwrap();
        assert_eq!(adapter(&device.unwrap()), None);
    }
}
