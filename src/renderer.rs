use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::os::raw::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

static ACTIVE_RENDERERS: AtomicU32 = AtomicU32::new(0);

use windows::core::{Interface, PCSTR};
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11PixelShader, ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE,
    D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD,
    D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_SRV,
    D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_P010,
    DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIFactory6, IDXGISwapChain1,
    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
};

use crate::config::FitMode;
use crate::probe::{
    lw_ff_close, lw_ff_decoder_name, lw_ff_duration, lw_ff_fps, lw_ff_height, lw_ff_is_hw,
    lw_ff_next_frame, lw_ff_open, lw_ff_seek, lw_ff_width, LwDecodedFrameRaw, LwDecoderRaw,
    LW_ERR_EOF, LW_ERR_NONE, LW_FMT_CPU_BGRA, LW_FMT_D3D11_NV12, LW_FMT_D3D11_P010,
};

const HLSL_SRC: &str = r#"
cbuffer Params : register(b0) {
    float2 uv_scale;
    float2 uv_offset;
    int rotation_steps; // 0, 1 (90 CW), 2 (180), 3 (270 CW)
    int color_space;    // 0=BT.709, 1=BT.601, 2=BT.2020
    int color_range;    // 0=limited, 1=full
    int input_mode;     // 0=NV12/P010 Y+UV, 1=BGRA
};

struct VSOut {
    float4 pos : SV_POSITION;
    float2 uv  : TEXCOORD0;
};

VSOut vs_main(uint vid : SV_VertexID) {
    VSOut o;
    float2 p;
    float2 u;
    if (vid == 0) { p = float2(-1.0,  1.0); u = float2(0.0, 0.0); }
    else if (vid == 1) { p = float2( 1.0,  1.0); u = float2(1.0, 0.0); }
    else if (vid == 2) { p = float2(-1.0, -1.0); u = float2(0.0, 1.0); }
    else { p = float2( 1.0, -1.0); u = float2(1.0, 1.0); }
    o.pos = float4(p, 0.0, 1.0);
    o.uv = u;
    return o;
}

Texture2D tex0 : register(t0); // Y plane or BGRA
Texture2D tex1 : register(t1); // UV plane
SamplerState samp0 : register(s0);

float4 ps_main(VSOut inp) : SV_TARGET {
    float2 uv = (inp.uv - 0.5) * uv_scale + 0.5 + uv_offset;
    if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }

    // Apply source rotation metadata.
    float2 suv = uv;
    if (rotation_steps == 1) {
        suv = float2(uv.y, 1.0 - uv.x);
    } else if (rotation_steps == 2) {
        suv = float2(1.0 - uv.x, 1.0 - uv.y);
    } else if (rotation_steps == 3) {
        suv = float2(1.0 - uv.y, uv.x);
    }

    if (input_mode == 1) {
        float4 c = tex0.Sample(samp0, suv);
        return float4(c.rgb, 1.0);
    }

    float y = tex0.Sample(samp0, suv).r;
    float2 uvv = tex1.Sample(samp0, suv).rg;

    if (color_range == 0) {
        // Limited range (16..235 / 16..240)
        y = (y - 16.0 / 255.0) * (255.0 / 219.0);
        uvv = (uvv - 128.0 / 255.0) * (255.0 / 224.0);
    } else {
        uvv = uvv - 0.5;
    }

    float u = uvv.x;
    float v = uvv.y;
    float3 rgb;
    if (color_space == 1) {
        // BT.601
        rgb.r = y + 1.402 * v;
        rgb.g = y - 0.344136 * u - 0.714136 * v;
        rgb.b = y + 1.772 * u;
    } else if (color_space == 2) {
        // BT.2020 NCL
        rgb.r = y + 1.4746 * v;
        rgb.g = y - 0.164553 * u - 0.571353 * v;
        rgb.b = y + 1.8814 * u;
    } else {
        // BT.709 (default HD/4K)
        rgb.r = y + 1.5748 * v;
        rgb.g = y - 0.187324 * u - 0.468124 * v;
        rgb.b = y + 1.8556 * u;
    }
    return float4(saturate(rgb), 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct ShaderParams {
    uv_scale: [f32; 2],
    uv_offset: [f32; 2],
    rotation_steps: i32,
    color_space: i32,
    color_range: i32,
    input_mode: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybackMetrics {
    pub active: bool,
    pub playing: bool,
    pub paused: bool,
    pub pause_reason: Option<String>,
    pub file_path: Option<String>,
    pub decoder_name: String,
    pub hw_accel: bool,
    pub gpu_adapter: String,
    pub source_width: i32,
    pub source_height: i32,
    pub source_fps: f64,
    pub presented_fps: f64,
    pub duration_sec: f64,
    pub position_sec: f64,
    pub total_frames: u64,
    pub decode_calls: u64,
    pub present_calls: u64,
    pub renderer_ticks: u64,
    pub active_renderers: u32,
    pub unloaded: bool,
    pub unload_count: u64,
    pub last_unload_reason: Option<String>,
    pub last_resume_ms: f64,
    pub queued_cmds: usize,
    pub dropped_frames: u64,
    pub failed_presents: u64,
    pub missed_presents: u64,
    pub steady_overruns: u64,
    pub decode_avg_ms: f64,
    pub decode_max_ms: f64,
    pub lock_wait_avg_ms: f64,
    pub lock_wait_max_ms: f64,
    pub present_avg_ms: f64,
    pub present_max_ms: f64,
    pub loop_boundary_avg_ms: f64,
    pub loop_boundary_max_ms: f64,
    pub resume_max_ms: f64,
    pub resume_count: u64,
    pub time_to_first_frame_ms: f64,
    pub last_resume_was_cold: bool,
    pub prebuffer_stale_dropped: u64,
    pub last_present_hr: Option<String>,
    pub loop_count: u64,
    pub last_loop_gap_ms: f64,
    pub worst_loop_gap_ms: f64,
    pub last_error: Option<String>,
}

impl Default for PlaybackMetrics {
    fn default() -> Self {
        Self {
            active: false,
            playing: false,
            paused: false,
            pause_reason: None,
            file_path: None,
            decoder_name: String::new(),
            hw_accel: false,
            gpu_adapter: String::new(),
            source_width: 0,
            source_height: 0,
            source_fps: 0.0,
            presented_fps: 0.0,
            duration_sec: 0.0,
            position_sec: 0.0,
            total_frames: 0,
            decode_calls: 0,
            present_calls: 0,
            renderer_ticks: 0,
            active_renderers: 0,
            unloaded: false,
            unload_count: 0,
            last_unload_reason: None,
            last_resume_ms: 0.0,
            queued_cmds: 0,
            dropped_frames: 0,
            failed_presents: 0,
            missed_presents: 0,
            steady_overruns: 0,
            decode_avg_ms: 0.0,
            decode_max_ms: 0.0,
            lock_wait_avg_ms: 0.0,
            lock_wait_max_ms: 0.0,
            present_avg_ms: 0.0,
            present_max_ms: 0.0,
            loop_boundary_avg_ms: 0.0,
            loop_boundary_max_ms: 0.0,
            resume_max_ms: 0.0,
            resume_count: 0,
            time_to_first_frame_ms: 0.0,
            last_resume_was_cold: false,
            prebuffer_stale_dropped: 0,
            last_present_hr: None,
            loop_count: 0,
            last_loop_gap_ms: 0.0,
            worst_loop_gap_ms: 0.0,
            last_error: None,
        }
    }
}

pub enum RenderCmd {
    Load {
        path: String,
        trim_start: f64,
        trim_end: Option<f64>,
        fit_mode: FitMode,
    },
    SetFitMode(FitMode),
    SetTrim {
        start: f64,
        end: Option<f64>,
    },
    SetPaused(bool, Option<String>),
    /// Unload decoders, staged prebuffer, and 4K GPU playback textures, keeping only
    /// one downscaled still (<= 1280x720) so the desktop never flashes.
    ReleaseMemory(String),
    Resize {
        width: u32,
        height: u32,
    },
    Stop,
    Shutdown,
}

struct D3DLock {
    mutex: Mutex<()>,
}

// Guard is leaked/owned via Arc raw pointer inside AVD3D11VADeviceContext for lifetime of renderer.
extern "C" fn d3d_lock_fn(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    unsafe {
        let lock = &*(ctx as *const D3DLock);
        std::mem::forget(lock.mutex.lock());
    }
}

extern "C" fn d3d_unlock_fn(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    unsafe {
        let lock = &*(ctx as *const D3DLock);
        lock.mutex.force_unlock();
    }
}

struct DecoderHandle {
    ptr: *mut LwDecoderRaw,
}
unsafe impl Send for DecoderHandle {}
impl Drop for DecoderHandle {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { lw_ff_close(self.ptr) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

#[derive(Clone)]
struct GpuFrameSlot {
    tex: ID3D11Texture2D,
    srv0: ID3D11ShaderResourceView,
    srv1: Option<ID3D11ShaderResourceView>,
    width: i32,
    height: i32,
    format: i32, // LW_FMT_*
    color_space: i32,
    color_range: i32,
    rotation_deg: i32,
    pts_sec: f64,
    duration_sec: f64,
}

struct StagedLoop {
    decoder: DecoderHandle,
    first_slot: GpuFrameSlot,
}

struct D3DContext {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swapchain: IDXGISwapChain1,
    rtv: ID3D11RenderTargetView,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    adapter_name: String,
    width: u32,
    height: u32,
    lock: Arc<D3DLock>,
}

fn pick_best_adapter() -> Option<(IDXGIAdapter1, String)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let adapter: IDXGIAdapter1 = if let Ok(f6) = factory.cast::<IDXGIFactory6>() {
            f6.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
                .ok()?
        } else {
            factory.EnumAdapters1(0).ok()?
        };
        let desc = adapter.GetDesc1().ok()?;
        let len = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..len]);
        Some((adapter, name))
    }
}

fn compile_shader(entry: &[u8], target: &[u8]) -> Result<Vec<u8>, String> {
    unsafe {
        let mut blob = None;
        let mut err = None;
        let hr = D3DCompile(
            HLSL_SRC.as_ptr() as *const _,
            HLSL_SRC.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr()),
            PCSTR(target.as_ptr()),
            0,
            0,
            &mut blob,
            Some(&mut err),
        );
        if hr.is_err() {
            let msg = if let Some(eb) = err {
                let s = std::slice::from_raw_parts(
                    eb.GetBufferPointer() as *const u8,
                    eb.GetBufferSize(),
                );
                String::from_utf8_lossy(s).to_string()
            } else {
                format!("D3DCompile failed: {hr:?}")
            };
            return Err(msg);
        }
        let b = blob.ok_or_else(|| "Empty shader blob".to_string())?;
        let slice =
            std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize());
        Ok(slice.to_vec())
    }
}

fn create_d3d_context(hwnd: HWND, width: u32, height: u32) -> Result<D3DContext, String> {
    unsafe {
        let (adapter, adapter_name) =
            pick_best_adapter().ok_or_else(|| "No DXGI GPU adapter found.".to_string())?;

        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut chosen_level = D3D_FEATURE_LEVEL::default();

        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            None,
            flags,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut chosen_level),
            Some(&mut context),
        )
        .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;

        let device = device.ok_or_else(|| "D3D11CreateDevice returned null device.".to_string())?;
        let context =
            context.ok_or_else(|| "D3D11CreateDevice returned null context.".to_string())?;

        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }

        let factory: IDXGIFactory1 = CreateDXGIFactory1()
            .map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?;
        let factory2: windows::Win32::Graphics::Dxgi::IDXGIFactory2 = factory
            .cast()
            .map_err(|e| format!("IDXGIFactory2 cast failed: {e}"))?;

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width.max(1),
            Height: height.max(1),
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: windows::Win32::Graphics::Dxgi::Common::DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };

        let swapchain: IDXGISwapChain1 = factory2
            .CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)
            .map_err(|e| format!("CreateSwapChainForHwnd failed: {e}"))?;

        let back: ID3D11Texture2D = swapchain
            .GetBuffer(0)
            .map_err(|e| format!("SwapChain GetBuffer failed: {e}"))?;
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        device
            .CreateRenderTargetView(&back, None, Some(&mut rtv))
            .map_err(|e| format!("CreateRenderTargetView failed: {e}"))?;
        let rtv = rtv.ok_or_else(|| "Null RTV".to_string())?;

        let vs_bin = compile_shader(b"vs_main\0", b"vs_5_0\0")?;
        let ps_bin = compile_shader(b"ps_main\0", b"ps_5_0\0")?;
        let mut vs: Option<ID3D11VertexShader> = None;
        let mut ps: Option<ID3D11PixelShader> = None;
        device
            .CreateVertexShader(&vs_bin, None, Some(&mut vs))
            .map_err(|e| format!("CreateVertexShader failed: {e}"))?;
        device
            .CreatePixelShader(&ps_bin, None, Some(&mut ps))
            .map_err(|e| format!("CreatePixelShader failed: {e}"))?;

        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: ((std::mem::size_of::<ShaderParams>() + 15) / 16 * 16) as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let init_params = ShaderParams {
            uv_scale: [1.0, 1.0],
            uv_offset: [0.0, 0.0],
            rotation_steps: 0,
            color_space: 0,
            color_range: 0,
            input_mode: 0,
        };
        let cb_data = D3D11_SUBRESOURCE_DATA {
            pSysMem: &init_params as *const _ as *const _,
            SysMemPitch: 0,
            SysMemSlicePitch: 0,
        };
        let mut cb: Option<ID3D11Buffer> = None;
        device
            .CreateBuffer(&cb_desc, Some(&cb_data), Some(&mut cb))
            .map_err(|e| format!("CreateBuffer failed: {e}"))?;

        let samp_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MipLODBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
        };
        let mut sampler: Option<ID3D11SamplerState> = None;
        device
            .CreateSamplerState(&samp_desc, Some(&mut sampler))
            .map_err(|e| format!("CreateSamplerState failed: {e}"))?;

        Ok(D3DContext {
            device,
            context,
            swapchain,
            rtv,
            vs: vs.unwrap(),
            ps: ps.unwrap(),
            cb: cb.unwrap(),
            sampler: sampler.unwrap(),
            adapter_name,
            width: width.max(1),
            height: height.max(1),
            lock: Arc::new(D3DLock {
                mutex: Mutex::new(()),
            }),
        })
    }
}

fn ensure_slot(
    device: &ID3D11Device,
    existing: &mut Option<GpuFrameSlot>,
    w: i32,
    h: i32,
    fmt: i32,
) -> Result<(), String> {
    if let Some(s) = existing.as_ref() {
        if s.width == w && s.height == h && s.format == fmt {
            return Ok(());
        }
    }
    let (dxgi_fmt, usage, cpu_access, is_yuv, y_fmt, uv_fmt): (
        DXGI_FORMAT,
        _,
        u32,
        bool,
        DXGI_FORMAT,
        DXGI_FORMAT,
    ) = match fmt {
        LW_FMT_D3D11_NV12 => (
            DXGI_FORMAT_NV12,
            D3D11_USAGE_DEFAULT,
            0,
            true,
            DXGI_FORMAT_R8_UNORM,
            DXGI_FORMAT_R8G8_UNORM,
        ),
        LW_FMT_D3D11_P010 => (
            DXGI_FORMAT_P010,
            D3D11_USAGE_DEFAULT,
            0,
            true,
            DXGI_FORMAT_R16_UNORM,
            DXGI_FORMAT_R16G16_UNORM,
        ),
        LW_FMT_CPU_BGRA => (
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_USAGE_DYNAMIC,
            D3D11_CPU_ACCESS_WRITE.0 as u32,
            false,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_FORMAT_B8G8R8A8_UNORM,
        ),
        _ => return Err("Unsupported decoded frame format.".to_string()),
    };

    let tdesc = D3D11_TEXTURE2D_DESC {
        Width: w.max(1) as u32,
        Height: h.max(1) as u32,
        MipLevels: 1,
        ArraySize: 1,
        Format: dxgi_fmt,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: cpu_access,
        MiscFlags: 0,
    };

    unsafe {
        let mut tex: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&tdesc, None, Some(&mut tex))
            .map_err(|e| format!("CreateTexture2D failed: {e}"))?;
        let tex = tex.unwrap();

        let srv0_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: y_fmt,
            ViewDimension: windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let mut srv0: Option<ID3D11ShaderResourceView> = None;
        device
            .CreateShaderResourceView(&tex, Some(&srv0_desc), Some(&mut srv0))
            .map_err(|e| format!("CreateShaderResourceView(Y/BGRA) failed: {e}"))?;

        let srv1 = if is_yuv {
            let srv1_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: uv_fmt,
                ViewDimension: windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                    },
                },
            };
            let mut s1: Option<ID3D11ShaderResourceView> = None;
            device
                .CreateShaderResourceView(&tex, Some(&srv1_desc), Some(&mut s1))
                .map_err(|e| format!("CreateShaderResourceView(UV) failed: {e}"))?;
            s1
        } else {
            None
        };

        *existing = Some(GpuFrameSlot {
            tex,
            srv0: srv0.unwrap(),
            srv1,
            width: w,
            height: h,
            format: fmt,
            color_space: 0,
            color_range: 0,
            rotation_deg: 0,
            pts_sec: 0.0,
            duration_sec: 1.0 / 30.0,
        });
    }
    Ok(())
}

fn upload_frame_into_slot(
    d3d: &D3DContext,
    slot_opt: &mut Option<GpuFrameSlot>,
    f: &LwDecodedFrameRaw,
) -> Result<(), String> {
    let _g = d3d.lock.mutex.lock();
    ensure_slot(&d3d.device, slot_opt, f.width, f.height, f.format)?;
    let slot = slot_opt.as_mut().unwrap();
    slot.color_space = f.color_space;
    slot.color_range = f.color_range;
    slot.rotation_deg = f.rotation_deg;
    slot.pts_sec = f.pts_sec;
    slot.duration_sec = f.duration_sec;

    unsafe {
        if f.format == LW_FMT_D3D11_NV12 || f.format == LW_FMT_D3D11_P010 {
            if f.d3d11_texture.is_null() {
                return Err("Null D3D11 texture from hardware decoder.".to_string());
            }
            let src_tex: ID3D11Texture2D =
                ID3D11Texture2D::from_raw_borrowed(&(f.d3d11_texture as *mut c_void))
                    .ok_or_else(|| "Invalid borrowed D3D11 texture.".to_string())?
                    .clone();
            d3d.context.CopySubresourceRegion(
                &slot.tex,
                0,
                0,
                0,
                0,
                &src_tex,
                f.d3d11_subresource,
                None,
            );
        } else if f.format == LW_FMT_CPU_BGRA {
            if f.cpu_data.is_null() {
                return Err("Null CPU frame data.".to_string());
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            d3d.context
                .Map(&slot.tex, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .map_err(|e| format!("Map staging texture failed: {e}"))?;
            let row_bytes = (f.width * 4) as usize;
            let src_stride = f.cpu_stride as usize;
            let dst_stride = mapped.RowPitch as usize;
            let dst_base = mapped.pData as *mut u8;
            for y in 0..f.height as usize {
                std::ptr::copy_nonoverlapping(
                    f.cpu_data.add(y * src_stride),
                    dst_base.add(y * dst_stride),
                    row_bytes,
                );
            }
            d3d.context.Unmap(&slot.tex, 0);
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PresentOutcome {
    Displayed,
    Occluded,
    Missed,
    Failed(i32),
}

const DXGI_STATUS_OCCLUDED_HR: i32 = 0x087A_0001u32 as i32;
const DXGI_ERROR_WAS_STILL_DRAWING_HR: i32 = 0x887A_000Au32 as i32;

fn draw_and_present(
    d3d: &D3DContext,
    slot: &GpuFrameSlot,
    fit_mode: FitMode,
) -> (PresentOutcome, f64, f64) {
    let lock_t0 = Instant::now();
    let _g = d3d.lock.mutex.lock();
    let lock_wait_ms = lock_t0.elapsed().as_secs_f64() * 1000.0;
    let t0 = Instant::now();
    let dst_w = d3d.width.max(1) as f32;
    let dst_h = d3d.height.max(1) as f32;
    let rot_steps = ((slot.rotation_deg % 360) + 360) % 360 / 90;
    let (src_w, src_h) = if rot_steps % 2 == 1 {
        (slot.height.max(1) as f32, slot.width.max(1) as f32)
    } else {
        (slot.width.max(1) as f32, slot.height.max(1) as f32)
    };
    let dst_ar = dst_w / dst_h;
    let src_ar = src_w / src_h;

    let (scale_x, scale_y) = match fit_mode {
        FitMode::Fit => {
            if dst_ar > src_ar {
                (dst_ar / src_ar, 1.0)
            } else {
                (1.0, src_ar / dst_ar)
            }
        }
        FitMode::Fill => {
            if dst_ar > src_ar {
                (1.0, src_ar / dst_ar)
            } else {
                (dst_ar / src_ar, 1.0)
            }
        }
    };

    let params = ShaderParams {
        uv_scale: [scale_x, scale_y],
        uv_offset: [0.0, 0.0],
        rotation_steps: rot_steps,
        color_space: slot.color_space,
        color_range: slot.color_range,
        input_mode: if slot.format == LW_FMT_CPU_BGRA { 1 } else { 0 },
    };

    let hr = unsafe {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if d3d
            .context
            .Map(&d3d.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
            .is_ok()
        {
            std::ptr::copy_nonoverlapping(
                &params as *const _ as *const u8,
                mapped.pData as *mut u8,
                std::mem::size_of::<ShaderParams>(),
            );
            d3d.context.Unmap(&d3d.cb, 0);
        }

        let clear = [0.0f32, 0.0, 0.0, 1.0];
        d3d.context.ClearRenderTargetView(&d3d.rtv, &clear);
        d3d.context
            .OMSetRenderTargets(Some(&[Some(d3d.rtv.clone())]), None);

        let vp = windows::Win32::Graphics::Direct3D11::D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: dst_w,
            Height: dst_h,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        d3d.context.RSSetViewports(Some(&[vp]));
        d3d.context
            .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
        d3d.context.IASetInputLayout(None);
        d3d.context.VSSetShader(&d3d.vs, None);
        d3d.context.PSSetShader(&d3d.ps, None);
        d3d.context.PSSetConstantBuffers(0, Some(&[Some(d3d.cb.clone())]));
        d3d.context
            .PSSetSamplers(0, Some(&[Some(d3d.sampler.clone())]));

        let srvs = if let Some(s1) = slot.srv1.as_ref() {
            [Some(slot.srv0.clone()), Some(s1.clone())]
        } else {
            [Some(slot.srv0.clone()), None]
        };
        d3d.context.PSSetShaderResources(0, Some(&srvs));
        d3d.context.Draw(4, 0);

        // Unbind SRVs so textures can be safely updated next frame.
        d3d.context.PSSetShaderResources(0, Some(&[None, None]));

        // Present immediately on our exact source-PTS schedule (no fake 30->60 duplication).
        d3d.swapchain.Present(0, DXGI_PRESENT(0))
    };
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let outcome = if hr.0 == DXGI_STATUS_OCCLUDED_HR {
        PresentOutcome::Occluded
    } else if hr.0 == DXGI_ERROR_WAS_STILL_DRAWING_HR {
        PresentOutcome::Missed
    } else if hr.is_err() {
        PresentOutcome::Failed(hr.0)
    } else {
        PresentOutcome::Displayed
    };
    (outcome, lock_wait_ms, elapsed_ms)
}

fn open_decoder(d3d: &D3DContext, path: &str) -> Result<DecoderHandle, String> {
    let c_path = CString::new(path).map_err(|_| "Path contains NUL byte.".to_string())?;
    let mut err_buf = [0i8; 256];
    let dev_ptr = d3d.device.as_raw();
    let ctx_ptr = d3d.context.as_raw();
    let lock_ptr = Arc::as_ptr(&d3d.lock) as *mut c_void;

    let ptr = unsafe {
        lw_ff_open(
            c_path.as_ptr(),
            dev_ptr,
            ctx_ptr,
            lock_ptr,
            Some(d3d_lock_fn),
            Some(d3d_unlock_fn),
            1,
            err_buf.as_mut_ptr(),
            err_buf.len() as i32,
        )
    };
    if ptr.is_null() {
        let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()).to_string_lossy().to_string() };
        return Err(if msg.is_empty() {
            "Failed to open video decoder.".to_string()
        } else {
            msg
        });
    }
    Ok(DecoderHandle { ptr })
}

fn read_one_slot(
    d3d: &D3DContext,
    dec: &DecoderHandle,
    slot_opt: &mut Option<GpuFrameSlot>,
) -> Result<(), i32> {
    let mut raw: LwDecodedFrameRaw = unsafe { std::mem::zeroed() };
    let r = unsafe { lw_ff_next_frame(dec.ptr, &mut raw) };
    if r != LW_ERR_NONE {
        return Err(r);
    }
    if upload_frame_into_slot(d3d, slot_opt, &raw).is_err() {
        return Err(-5);
    }
    Ok(())
}

fn high_res_wait(timer: HANDLE, duration: Duration) {
    if duration.is_zero() {
        return;
    }
    if !timer.is_invalid() && duration > Duration::from_millis(1) {
        let due_100ns = -((duration.as_nanos() / 100) as i64).max(1);
        unsafe {
            if SetWaitableTimer(timer, &due_100ns, 0, None, None, false).is_ok() {
                let _ = WaitForSingleObject(timer, 500);
                return;
            }
        }
    }
    thread::sleep(duration);
}

/// Renders `slot` once into a compact downscaled BGRA texture (<= 1280x720) using the
/// existing HLSL shader so the desktop retains the last frame with minimal VRAM (< 3.7 MB).
fn capture_downscaled_still(d3d: &D3DContext, slot: &GpuFrameSlot) -> Option<GpuFrameSlot> {
    let rot_steps = ((slot.rotation_deg % 360) + 360) % 360 / 90;
    let (src_w, src_h) = if rot_steps % 2 == 1 {
        (slot.height.max(1) as f64, slot.width.max(1) as f64)
    } else {
        (slot.width.max(1) as f64, slot.height.max(1) as f64)
    };
    let scale = (1280.0 / src_w).min(720.0 / src_h).min(1.0);
    let tw = ((src_w * scale).round() as i32).max(1);
    let th = ((src_h * scale).round() as i32).max(1);

    let _g = d3d.lock.mutex.lock();
    let tdesc = D3D11_TEXTURE2D_DESC {
        Width: tw as u32,
        Height: th as u32,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };

    unsafe {
        let mut tex: Option<ID3D11Texture2D> = None;
        d3d.device.CreateTexture2D(&tdesc, None, Some(&mut tex)).ok()?;
        let tex = tex?;

        let mut rtv: Option<ID3D11RenderTargetView> = None;
        d3d.device
            .CreateRenderTargetView(&tex, None, Some(&mut rtv))
            .ok()?;
        let rtv = rtv?;

        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            ViewDimension: windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let mut srv0: Option<ID3D11ShaderResourceView> = None;
        d3d.device
            .CreateShaderResourceView(&tex, Some(&srv_desc), Some(&mut srv0))
            .ok()?;
        let srv0 = srv0?;

        let params = ShaderParams {
            uv_scale: [1.0, 1.0],
            uv_offset: [0.0, 0.0],
            rotation_steps: rot_steps,
            color_space: slot.color_space,
            color_range: slot.color_range,
            input_mode: if slot.format == LW_FMT_CPU_BGRA { 1 } else { 0 },
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if d3d
            .context
            .Map(&d3d.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
            .is_ok()
        {
            std::ptr::copy_nonoverlapping(
                &params as *const _ as *const u8,
                mapped.pData as *mut u8,
                std::mem::size_of::<ShaderParams>(),
            );
            d3d.context.Unmap(&d3d.cb, 0);
        }

        let clear = [0.0f32, 0.0, 0.0, 1.0];
        d3d.context.ClearRenderTargetView(&rtv, &clear);
        d3d.context.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
        let vp = windows::Win32::Graphics::Direct3D11::D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: tw as f32,
            Height: th as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        d3d.context.RSSetViewports(Some(&[vp]));
        d3d.context
            .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
        d3d.context.IASetInputLayout(None);
        d3d.context.VSSetShader(&d3d.vs, None);
        d3d.context.PSSetShader(&d3d.ps, None);
        d3d.context.PSSetConstantBuffers(0, Some(&[Some(d3d.cb.clone())]));
        d3d.context
            .PSSetSamplers(0, Some(&[Some(d3d.sampler.clone())]));
        let srvs = if let Some(s1) = slot.srv1.as_ref() {
            [Some(slot.srv0.clone()), Some(s1.clone())]
        } else {
            [Some(slot.srv0.clone()), None]
        };
        d3d.context.PSSetShaderResources(0, Some(&srvs));
        d3d.context.Draw(4, 0);
        d3d.context.PSSetShaderResources(0, Some(&[None, None]));
        d3d.context.OMSetRenderTargets(None, None);
        drop(rtv);

        Some(GpuFrameSlot {
            tex,
            srv0,
            srv1: None,
            width: tw,
            height: th,
            format: LW_FMT_CPU_BGRA, // pixel shader treats as BGRA directly
            color_space: 0,
            color_range: 1,
            rotation_deg: 0,
            pts_sec: slot.pts_sec,
            duration_sec: slot.duration_sec,
        })
    }
}

fn spawn_prebuffer_worker(
    d3d: Arc<D3DContext>,
    path: String,
    trim_start: f64,
    cancel: Arc<AtomicBool>,
    gen: Arc<AtomicU64>,
    my_gen: u64,
    stale_dropped: Arc<AtomicU64>,
    out_slot: Arc<Mutex<Option<StagedLoop>>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        if cancel.load(Ordering::Relaxed) || gen.load(Ordering::Acquire) != my_gen {
            return;
        }
        let Ok(dec) = open_decoder(&d3d, &path) else {
            return;
        };
        if trim_start > 0.05 {
            unsafe {
                let _ = lw_ff_seek(dec.ptr, trim_start);
            }
        }
        if cancel.load(Ordering::Relaxed) || gen.load(Ordering::Acquire) != my_gen {
            stale_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let mut slot: Option<GpuFrameSlot> = None;
        if read_one_slot(&d3d, &dec, &mut slot).is_ok() {
            if let Some(first_slot) = slot {
                let mut guard = out_slot.lock();
                if !cancel.load(Ordering::Relaxed) && gen.load(Ordering::Acquire) == my_gen {
                    *guard = Some(StagedLoop {
                        decoder: dec,
                        first_slot,
                    });
                } else {
                    stale_dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    })
}

fn stop_prebuffer(
    cancel: &Arc<AtomicBool>,
    gen: &Arc<AtomicU64>,
    join: &mut Option<JoinHandle<()>>,
    staged: &Arc<Mutex<Option<StagedLoop>>>,
) {
    gen.fetch_add(1, Ordering::Release);
    cancel.store(true, Ordering::SeqCst);
    *staged.lock() = None;
    if let Some(j) = join.take() {
        let _ = j.join();
    }
    *staged.lock() = None;
}

/// Cancels any in-flight prebuffer decode worker when entering a short warm pause,
/// while preserving an already-completed (completely inert) `StagedLoop` so short
/// pause/resume cycles don't thrash a second 4K60 D3D11VA decoder. `ReleaseMemory`
/// (after 10s away or immediately on fullscreen/lock) always drops `StagedLoop`.
fn quiesce_prebuffer_on_pause(
    cancel: &Arc<AtomicBool>,
    gen: &Arc<AtomicU64>,
    join: &mut Option<JoinHandle<()>>,
    staged: &Arc<Mutex<Option<StagedLoop>>>,
) -> bool {
    if staged.lock().is_some() {
        // Worker already finished storing its inert loop slot; ensure thread handle is joined.
        if let Some(j) = join.take() {
            let _ = j.join();
        }
        return true;
    }
    // Worker is still active or hasn't populated staged: cancel and join immediately
    // so zero decoding runs while paused.
    gen.fetch_add(1, Ordering::Release);
    cancel.store(true, Ordering::SeqCst);
    if let Some(j) = join.take() {
        let _ = j.join();
    }
    // Worker might have completed right before checking cancel; keep it if valid,
    // wait — we bumped gen so drop anything stale cleanly.
    *staged.lock() = None;
    false
}

fn resize_swapchain(d3d: &mut D3DContext, width: u32, height: u32) {
    let w = width.max(1);
    let h = height.max(1);
    if w == d3d.width && h == d3d.height {
        return;
    }
    let _g = d3d.lock.mutex.lock();
    unsafe {
        d3d.context.OMSetRenderTargets(None, None);
        // Drop old RTV before ResizeBuffers by replacing temporarily with dummy? We need to release RTV.
        // Recreate via direct drop-then-create using mem::ManuallyDrop or Option.
        // Safe workaround: keep ResizeBuffers working cleanly by calling Flush first.
        d3d.context.Flush();
        // We cannot drop d3d.rtv directly while non-Option, so recreate RTV after replacing via read/write.
        let dummy: Option<ID3D11RenderTargetView> = None;
        let _ = dummy;
    }
}

const MAX_CMD_QUEUE: usize = 16;

struct CmdQueue {
    items: Mutex<VecDeque<RenderCmd>>,
    cv: Condvar,
}

impl CmdQueue {
    fn new() -> Self {
        Self {
            items: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
        }
    }
    fn push(&self, cmd: RenderCmd) {
        let mut q = self.items.lock();
        // Coalesce idempotent/stateful commands so queue remains strictly bounded.
        match cmd {
            RenderCmd::SetPaused(_, _) => {
                q.retain(|c| !matches!(c, RenderCmd::SetPaused(_, _)));
            }
            RenderCmd::ReleaseMemory(_) => {
                q.retain(|c| !matches!(c, RenderCmd::ReleaseMemory(_)));
            }
            RenderCmd::SetFitMode(_) => {
                q.retain(|c| !matches!(c, RenderCmd::SetFitMode(_)));
            }
            RenderCmd::SetTrim { .. } => {
                q.retain(|c| !matches!(c, RenderCmd::SetTrim { .. }));
            }
            RenderCmd::Resize { .. } => {
                q.retain(|c| !matches!(c, RenderCmd::Resize { .. }));
            }
            _ => {}
        }
        while q.len() >= MAX_CMD_QUEUE {
            // Preserve Shutdown if present; drop oldest non-shutdown item.
            if let Some(idx) = q.iter().position(|c| !matches!(c, RenderCmd::Shutdown)) {
                q.remove(idx);
            } else {
                break;
            }
        }
        q.push_back(cmd);
        self.cv.notify_one();
    }
    fn len(&self) -> usize {
        self.items.lock().len()
    }
    fn pop_blocking(&self) -> RenderCmd {
        let mut q = self.items.lock();
        loop {
            if let Some(c) = q.pop_front() {
                return c;
            }
            self.cv.wait(&mut q);
        }
    }
    fn try_pop(&self) -> Option<RenderCmd> {
        self.items.lock().pop_front()
    }
}

pub struct RendererHandle {
    queue: Arc<CmdQueue>,
    metrics: Arc<Mutex<PlaybackMetrics>>,
    pending_resume_t0: Arc<Mutex<Option<Instant>>>,
    join: Option<JoinHandle<()>>,
}

impl RendererHandle {
    pub fn spawn(hwnd: HWND, width: u32, height: u32) -> Result<Self, String> {
        let queue = Arc::new(CmdQueue::new());
        let queue_bg = Arc::clone(&queue);
        let metrics = Arc::new(Mutex::new(PlaybackMetrics::default()));
        let metrics_bg = Arc::clone(&metrics);
        let pending_resume_t0 = Arc::new(Mutex::new(None::<Instant>));
        let pending_resume_t0_bg = Arc::clone(&pending_resume_t0);
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let hwnd_val = hwnd.0 as isize;

        let join = thread::spawn(move || {
            ACTIVE_RENDERERS.fetch_add(1, Ordering::SeqCst);
            let hwnd = HWND(hwnd_val as *mut _);
            let mut d3d = match create_d3d_context(hwnd, width, height) {
                Ok(c) => Arc::new(c),
                Err(e) => {
                    metrics_bg.lock().last_error = Some(e.clone());
                    ACTIVE_RENDERERS.fetch_sub(1, Ordering::SeqCst);
                    let _ = init_tx.send(Err(e));
                    return;
                }
            };
            metrics_bg.lock().gpu_adapter = d3d.adapter_name.clone();
            metrics_bg.lock().active_renderers = ACTIVE_RENDERERS.load(Ordering::SeqCst);
            let _ = init_tx.send(Ok(()));

            let timer = unsafe {
                CreateWaitableTimerExW(
                    None,
                    None,
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS.0,
                )
                .unwrap_or(HANDLE::default())
            };

            let mut cur_path: Option<String> = None;
            let mut fit_mode = FitMode::Fill;
            let mut trim_start = 0.0f64;
            let mut trim_end: Option<f64> = None;
            let mut paused = false;
            let mut pause_reason: Option<String> = None;

            let mut primary: Option<DecoderHandle> = None;
            let mut current_slot: Option<GpuFrameSlot> = None;
            let mut frozen_still: Option<GpuFrameSlot> = None;
            let staged: Arc<Mutex<Option<StagedLoop>>> = Arc::new(Mutex::new(None));
            let mut staged_cancel = Arc::new(AtomicBool::new(false));
            let prebuffer_gen = Arc::new(AtomicU64::new(0));
            let prebuffer_stale_dropped = Arc::new(AtomicU64::new(0));
            let mut prebuffer_join: Option<JoinHandle<()>> = None;
            let mut prebuffer_started = false;
            let mut unloaded = false;
            let mut unload_count: u64 = 0;
            let mut last_unload_reason: Option<String> = None;
            let mut last_resume_ms: f64 = 0.0;
            let mut resume_max_ms: f64 = 0.0;
            let mut resume_count: u64 = 0;
            let mut time_to_first_frame_ms: f64 = 0.0;
            let mut last_resume_was_cold = false;
            let mut awaiting_first_frame_after_resume = false;

            let mut loop_origin_instant = Instant::now();
            let mut loop_origin_pts = 0.0f64;
            let mut last_present_instant: Option<Instant> = None;
            let mut fps_window_start = Instant::now();
            let mut fps_window_frames: u64 = 0;
            let mut current_presented_fps: f64 = 0.0;
            let mut total_frames: u64 = 0;
            let mut decode_calls: u64 = 0;
            let mut present_calls: u64 = 0;
            let mut renderer_ticks: u64 = 0;
            let mut dropped_frames: u64 = 0;
            let mut failed_presents: u64 = 0;
            let mut missed_presents: u64 = 0;
            let mut steady_overruns: u64 = 0;
            let mut decode_sum_ms: f64 = 0.0;
            let mut decode_max_ms: f64 = 0.0;
            let mut lock_wait_sum_ms: f64 = 0.0;
            let mut lock_wait_max_ms: f64 = 0.0;
            let mut present_sum_ms: f64 = 0.0;
            let mut present_count_timed: u64 = 0;
            let mut present_max_ms: f64 = 0.0;
            let mut loop_boundary_sum_ms: f64 = 0.0;
            let mut loop_boundary_max_ms: f64 = 0.0;
            let mut last_present_hr: Option<String> = None;
            let mut loop_count: u64 = 0;
            let mut last_loop_gap_ms: f64 = 0.0;
            let mut worst_loop_gap_ms: f64 = 0.0;
            let mut source_fps: f64 = 30.0;
            let mut duration_sec: f64 = 0.0;
            let mut source_w: i32 = 0;
            let mut source_h: i32 = 0;
            let mut decoder_name = String::new();
            let mut hw_accel = false;
            let mut cur_pos_sec = 0.0f64;
            let mut last_error: Option<String> = None;

            let record_present = |outcome: PresentOutcome,
                                  lw_ms: f64,
                                  p_ms: f64,
                                  present_calls: &mut u64,
                                  total_frames: &mut u64,
                                  fps_window_frames: &mut u64,
                                  failed_presents: &mut u64,
                                  missed_presents: &mut u64,
                                  lock_wait_sum_ms: &mut f64,
                                  lock_wait_max_ms: &mut f64,
                                  present_sum_ms: &mut f64,
                                  present_count_timed: &mut u64,
                                  present_max_ms: &mut f64,
                                  last_present_hr: &mut Option<String>,
                                  last_present_instant: &mut Option<Instant>,
                                  count_in_fps: bool|
             -> bool {
                *lock_wait_sum_ms += lw_ms;
                if lw_ms > *lock_wait_max_ms {
                    *lock_wait_max_ms = lw_ms;
                }
                *present_sum_ms += p_ms;
                *present_count_timed += 1;
                if p_ms > *present_max_ms {
                    *present_max_ms = p_ms;
                }
                match outcome {
                    PresentOutcome::Displayed => {
                        *present_calls += 1;
                        *total_frames += 1;
                        if count_in_fps {
                            *fps_window_frames += 1;
                        }
                        *last_present_instant = Some(Instant::now());
                        true
                    }
                    PresentOutcome::Occluded => {
                        *missed_presents += 1;
                        *last_present_hr = Some("DXGI_STATUS_OCCLUDED".to_string());
                        false
                    }
                    PresentOutcome::Missed => {
                        *missed_presents += 1;
                        *last_present_hr = Some("DXGI_ERROR_WAS_STILL_DRAWING".to_string());
                        false
                    }
                    PresentOutcome::Failed(code) => {
                        *failed_presents += 1;
                        *last_present_hr = Some(format!("0x{:08X}", code as u32));
                        false
                    }
                }
            };

            let finish_resume_timer = |awaiting: &mut bool,
                                       last_resume_ms: &mut f64,
                                       resume_max_ms: &mut f64,
                                       time_to_first_frame_ms: &mut f64,
                                       resume_count: &mut u64,
                                       t0_holder: &Arc<Mutex<Option<Instant>>>| {
                if *awaiting {
                    let ms = t0_holder
                        .lock()
                        .take()
                        .map(|t0| t0.elapsed().as_secs_f64() * 1000.0)
                        .unwrap_or(0.0);
                    *last_resume_ms = ms;
                    *time_to_first_frame_ms = ms;
                    if ms > *resume_max_ms {
                        *resume_max_ms = ms;
                    }
                    *resume_count += 1;
                    *awaiting = false;
                }
            };

            let update_metrics = |metrics_bg: &Arc<Mutex<PlaybackMetrics>>,
                                  primary: &Option<DecoderHandle>,
                                  paused: bool,
                                  pause_reason: &Option<String>,
                                  cur_path: &Option<String>,
                                  decoder_name: &str,
                                  hw_accel: bool,
                                  adapter: &str,
                                  source_w: i32,
                                  source_h: i32,
                                  source_fps: f64,
                                  presented_fps: f64,
                                  duration_sec: f64,
                                  cur_pos_sec: f64,
                                  total_frames: u64,
                                  decode_calls: u64,
                                  present_calls: u64,
                                  renderer_ticks: u64,
                                  dropped_frames: u64,
                                  failed_presents: u64,
                                  missed_presents: u64,
                                  steady_overruns: u64,
                                  decode_sum_ms: f64,
                                  decode_max_ms: f64,
                                  lock_wait_sum_ms: f64,
                                  lock_wait_max_ms: f64,
                                  present_sum_ms: f64,
                                  present_count_timed: u64,
                                  present_max_ms: f64,
                                  loop_boundary_sum_ms: f64,
                                  loop_boundary_max_ms: f64,
                                  last_resume_ms: f64,
                                  resume_max_ms: f64,
                                  resume_count: u64,
                                  time_to_first_frame_ms: f64,
                                  last_resume_was_cold: bool,
                                  last_present_hr: &Option<String>,
                                  loop_count: u64,
                                  last_loop_gap_ms: f64,
                                  worst_loop_gap_ms: f64,
                                  last_error: &Option<String>| {
                let mut m = metrics_bg.lock();
                m.active = primary.is_some();
                m.playing = primary.is_some() && !paused;
                m.paused = paused;
                m.pause_reason = pause_reason.clone();
                m.file_path = cur_path.clone();
                m.decoder_name = decoder_name.to_string();
                m.hw_accel = hw_accel;
                m.gpu_adapter = adapter.to_string();
                m.source_width = source_w;
                m.source_height = source_h;
                m.source_fps = source_fps;
                m.presented_fps = presented_fps;
                m.duration_sec = duration_sec;
                m.position_sec = cur_pos_sec;
                m.total_frames = total_frames;
                m.decode_calls = decode_calls;
                m.present_calls = present_calls;
                m.renderer_ticks = renderer_ticks;
                m.active_renderers = ACTIVE_RENDERERS.load(Ordering::SeqCst);
                m.queued_cmds = queue_bg.len();
                m.dropped_frames = dropped_frames;
                m.failed_presents = failed_presents;
                m.missed_presents = missed_presents;
                m.steady_overruns = steady_overruns;
                m.decode_avg_ms = if decode_calls > 0 {
                    decode_sum_ms / decode_calls as f64
                } else {
                    0.0
                };
                m.decode_max_ms = decode_max_ms;
                m.lock_wait_avg_ms = if present_count_timed > 0 {
                    lock_wait_sum_ms / present_count_timed as f64
                } else {
                    0.0
                };
                m.lock_wait_max_ms = lock_wait_max_ms;
                m.present_avg_ms = if present_count_timed > 0 {
                    present_sum_ms / present_count_timed as f64
                } else {
                    0.0
                };
                m.present_max_ms = present_max_ms;
                m.loop_boundary_avg_ms = if loop_count > 0 {
                    loop_boundary_sum_ms / loop_count as f64
                } else {
                    0.0
                };
                m.loop_boundary_max_ms = loop_boundary_max_ms;
                m.last_resume_ms = last_resume_ms;
                m.resume_max_ms = resume_max_ms;
                m.resume_count = resume_count;
                m.time_to_first_frame_ms = time_to_first_frame_ms;
                m.last_resume_was_cold = last_resume_was_cold;
                m.prebuffer_stale_dropped = prebuffer_stale_dropped.load(Ordering::Relaxed);
                m.last_present_hr = last_present_hr.clone();
                m.loop_count = loop_count;
                m.last_loop_gap_ms = last_loop_gap_ms;
                m.worst_loop_gap_ms = worst_loop_gap_ms;
                m.last_error = last_error.clone();
            };

            loop {
                let mut m_un = metrics_bg.lock();
                m_un.unloaded = unloaded;
                m_un.unload_count = unload_count;
                m_un.last_unload_reason = last_unload_reason.clone();
                m_un.last_resume_ms = last_resume_ms;
                drop(m_un);

                // When idle, unloaded, or paused, BLOCK completely on Condvar (0 decode, 0 present, 0 ticks!).
                let first_cmd = if primary.is_none() || paused {
                    current_presented_fps = 0.0;
                    update_metrics(
                        &metrics_bg,
                        &primary,
                        paused,
                        &pause_reason,
                        &cur_path,
                        &decoder_name,
                        hw_accel,
                        &d3d.adapter_name,
                        source_w,
                        source_h,
                        source_fps,
                        0.0,
                        duration_sec,
                        cur_pos_sec,
                        total_frames,
                        decode_calls,
                        present_calls,
                        renderer_ticks,
                        dropped_frames,
                        failed_presents,
                        missed_presents,
                        steady_overruns,
                        decode_sum_ms,
                        decode_max_ms,
                        lock_wait_sum_ms,
                        lock_wait_max_ms,
                        present_sum_ms,
                        present_count_timed,
                        present_max_ms,
                        loop_boundary_sum_ms,
                        loop_boundary_max_ms,
                        last_resume_ms,
                        resume_max_ms,
                        resume_count,
                        time_to_first_frame_ms,
                        last_resume_was_cold,
                        &last_present_hr,
                        loop_count,
                        last_loop_gap_ms,
                        worst_loop_gap_ms,
                        &last_error,
                    );
                    Some(queue_bg.pop_blocking())
                } else {
                    queue_bg.try_pop()
                };

                let mut should_exit = false;
                let mut next_cmd = first_cmd;
                while let Some(cmd) = next_cmd {
                    match cmd {
                        RenderCmd::Load {
                            path,
                            trim_start: ts,
                            trim_end: te,
                            fit_mode: fm,
                        } => {
                            stop_prebuffer(
                                &staged_cancel,
                                &prebuffer_gen,
                                &mut prebuffer_join,
                                &staged,
                            );
                            primary = None;
                            current_slot = None;
                            frozen_still = None;
                            unloaded = false;
                            last_unload_reason = None;
                            prebuffer_started = false;
                            awaiting_first_frame_after_resume = false;
                            *pending_resume_t0_bg.lock() = None;

                            cur_path = Some(path.clone());
                            trim_start = ts.max(0.0);
                            trim_end = te.filter(|&e| e > trim_start + 0.1);
                            fit_mode = fm;
                            total_frames = 0;
                            decode_calls = 0;
                            present_calls = 0;
                            renderer_ticks = 0;
                            dropped_frames = 0;
                            failed_presents = 0;
                            missed_presents = 0;
                            steady_overruns = 0;
                            decode_sum_ms = 0.0;
                            decode_max_ms = 0.0;
                            lock_wait_sum_ms = 0.0;
                            lock_wait_max_ms = 0.0;
                            present_sum_ms = 0.0;
                            present_count_timed = 0;
                            present_max_ms = 0.0;
                            loop_boundary_sum_ms = 0.0;
                            loop_boundary_max_ms = 0.0;
                            last_present_hr = None;
                            loop_count = 0;
                            last_loop_gap_ms = 0.0;
                            worst_loop_gap_ms = 0.0;
                            fps_window_frames = 0;
                            fps_window_start = Instant::now();
                            current_presented_fps = 0.0;
                            last_present_instant = None;
                            last_error = None;

                            match open_decoder(&d3d, &path) {
                                Ok(dec) => {
                                    unsafe {
                                        source_w = lw_ff_width(dec.ptr);
                                        source_h = lw_ff_height(dec.ptr);
                                        source_fps = lw_ff_fps(dec.ptr).max(1.0);
                                        duration_sec = lw_ff_duration(dec.ptr);
                                        hw_accel = lw_ff_is_hw(dec.ptr) != 0;
                                        let dn = lw_ff_decoder_name(dec.ptr);
                                        decoder_name = if dn.is_null() {
                                            String::new()
                                        } else {
                                            CStr::from_ptr(dn).to_string_lossy().to_string()
                                        };
                                        if trim_start > 0.05 {
                                            let _ = lw_ff_seek(dec.ptr, trim_start);
                                        }
                                    }
                                    primary = Some(dec);
                                    if let Some(ref pdec) = primary {
                                        decode_calls += 1;
                                        let dt0 = Instant::now();
                                        let rr = read_one_slot(&d3d, pdec, &mut current_slot);
                                        let d_ms = dt0.elapsed().as_secs_f64() * 1000.0;
                                        decode_sum_ms += d_ms;
                                        if d_ms > decode_max_ms {
                                            decode_max_ms = d_ms;
                                        }
                                        if rr.is_ok() {
                                            if let Some(ref s) = current_slot {
                                                loop_origin_pts = s.pts_sec;
                                                cur_pos_sec = s.pts_sec;
                                                loop_origin_instant = Instant::now();
                                                let (outcome, lw_ms, p_ms) =
                                                    draw_and_present(&d3d, s, fit_mode);
                                                let _ = record_present(
                                                    outcome,
                                                    lw_ms,
                                                    p_ms,
                                                    &mut present_calls,
                                                    &mut total_frames,
                                                    &mut fps_window_frames,
                                                    &mut failed_presents,
                                                    &mut missed_presents,
                                                    &mut lock_wait_sum_ms,
                                                    &mut lock_wait_max_ms,
                                                    &mut present_sum_ms,
                                                    &mut present_count_timed,
                                                    &mut present_max_ms,
                                                    &mut last_present_hr,
                                                    &mut last_present_instant,
                                                    true,
                                                );
                                            }
                                        } else {
                                            last_error = Some(
                                                "Failed to decode first frame of selected video."
                                                    .to_string(),
                                            );
                                            primary = None;
                                        }
                                    }
                                    // Only spin up loop prebuffer worker if NOT paused.
                                    if primary.is_some() && !paused {
                                        let my_gen = prebuffer_gen.fetch_add(1, Ordering::AcqRel) + 1;
                                        staged_cancel = Arc::new(AtomicBool::new(false));
                                        prebuffer_join = Some(spawn_prebuffer_worker(
                                            Arc::clone(&d3d),
                                            path,
                                            trim_start,
                                            Arc::clone(&staged_cancel),
                                            Arc::clone(&prebuffer_gen),
                                            my_gen,
                                            Arc::clone(&prebuffer_stale_dropped),
                                            Arc::clone(&staged),
                                        ));
                                        prebuffer_started = true;
                                    }
                                }
                                Err(e) => {
                                    last_error = Some(e);
                                }
                            }
                        }
                        RenderCmd::SetFitMode(fm) => {
                            fit_mode = fm;
                            // Re-render active frame or compact downscaled still once.
                            let target_slot = current_slot.as_ref().or(frozen_still.as_ref());
                            if let Some(s) = target_slot {
                                let (outcome, lw_ms, p_ms) = draw_and_present(&d3d, s, fit_mode);
                                let _ = record_present(
                                    outcome,
                                    lw_ms,
                                    p_ms,
                                    &mut present_calls,
                                    &mut total_frames,
                                    &mut fps_window_frames,
                                    &mut failed_presents,
                                    &mut missed_presents,
                                    &mut lock_wait_sum_ms,
                                    &mut lock_wait_max_ms,
                                    &mut present_sum_ms,
                                    &mut present_count_timed,
                                    &mut present_max_ms,
                                    &mut last_present_hr,
                                    &mut last_present_instant,
                                    false,
                                );
                            }
                        }
                        RenderCmd::SetTrim { start, end } => {
                            trim_start = start.max(0.0);
                            trim_end = end.filter(|&e| e > trim_start + 0.1);
                            stop_prebuffer(
                                &staged_cancel,
                                &prebuffer_gen,
                                &mut prebuffer_join,
                                &staged,
                            );
                            prebuffer_started = false;
                            if !paused && !unloaded {
                                if let Some(ref p) = cur_path {
                                    let my_gen = prebuffer_gen.fetch_add(1, Ordering::AcqRel) + 1;
                                    staged_cancel = Arc::new(AtomicBool::new(false));
                                    prebuffer_join = Some(spawn_prebuffer_worker(
                                        Arc::clone(&d3d),
                                        p.clone(),
                                        trim_start,
                                        Arc::clone(&staged_cancel),
                                        Arc::clone(&prebuffer_gen),
                                        my_gen,
                                        Arc::clone(&prebuffer_stale_dropped),
                                        Arc::clone(&staged),
                                    ));
                                    prebuffer_started = true;
                                }
                            }
                        }
                        RenderCmd::ReleaseMemory(reason) => {
                            stop_prebuffer(
                                &staged_cancel,
                                &prebuffer_gen,
                                &mut prebuffer_join,
                                &staged,
                            );
                            prebuffer_started = false;

                            // Preserve one compact downscaled still (<= 1280x720) so the desktop
                            // never flashes if visible around foreground windows.
                            if frozen_still.is_none() {
                                if let Some(ref s) = current_slot {
                                    frozen_still = capture_downscaled_still(&d3d, s);
                                }
                            }

                            let had_resources = primary.is_some() || current_slot.is_some();
                            drop(primary.take());
                            drop(current_slot.take());

                            if had_resources {
                                unsafe {
                                    let _g = d3d.lock.mutex.lock();
                                    d3d.context.ClearState();
                                    d3d.context.Flush();
                                }
                                unload_count += 1;
                            }
                            unloaded = cur_path.is_some();
                            last_unload_reason = Some(reason);
                            current_presented_fps = 0.0;
                            metrics_bg.lock().unloaded = unloaded;
                            metrics_bg.lock().unload_count = unload_count;
                            metrics_bg.lock().last_unload_reason = last_unload_reason.clone();
                        }
                        RenderCmd::SetPaused(p, reason) => {
                            let was_paused = paused;
                            paused = p;
                            pause_reason = if p { reason } else { None };
                            if paused {
                                prebuffer_started = quiesce_prebuffer_on_pause(
                                    &staged_cancel,
                                    &prebuffer_gen,
                                    &mut prebuffer_join,
                                    &staged,
                                );
                                awaiting_first_frame_after_resume = false;
                                *pending_resume_t0_bg.lock() = None;
                                current_presented_fps = 0.0;
                            } else if was_paused && !paused {
                                if pending_resume_t0_bg.lock().is_none() {
                                    *pending_resume_t0_bg.lock() = Some(Instant::now());
                                }
                                awaiting_first_frame_after_resume = true;
                                if primary.is_none() {
                                    last_resume_was_cold = true;
                                    if let Some(ref path) = cur_path.clone() {
                                        match open_decoder(&d3d, path) {
                                            Ok(dec) => {
                                                unsafe {
                                                    source_w = lw_ff_width(dec.ptr);
                                                    source_h = lw_ff_height(dec.ptr);
                                                    source_fps = lw_ff_fps(dec.ptr).max(1.0);
                                                    duration_sec = lw_ff_duration(dec.ptr);
                                                    hw_accel = lw_ff_is_hw(dec.ptr) != 0;
                                                    let dn = lw_ff_decoder_name(dec.ptr);
                                                    decoder_name = if dn.is_null() {
                                                        String::new()
                                                    } else {
                                                        CStr::from_ptr(dn)
                                                            .to_string_lossy()
                                                            .to_string()
                                                    };
                                                    let seek_pos = cur_pos_sec.max(trim_start);
                                                    if seek_pos > 0.05 {
                                                        let _ = lw_ff_seek(dec.ptr, seek_pos);
                                                    }
                                                }
                                                primary = Some(dec);
                                                unloaded = false;
                                                if let Some(ref pdec) = primary {
                                                    decode_calls += 1;
                                                    let dt0 = Instant::now();
                                                    let rr = read_one_slot(
                                                        &d3d,
                                                        pdec,
                                                        &mut current_slot,
                                                    );
                                                    let d_ms = dt0.elapsed().as_secs_f64() * 1000.0;
                                                    decode_sum_ms += d_ms;
                                                    if d_ms > decode_max_ms {
                                                        decode_max_ms = d_ms;
                                                    }
                                                    if rr.is_ok() {
                                                        if let Some(ref s) = current_slot {
                                                            cur_pos_sec = s.pts_sec;
                                                            let (outcome, lw_ms, p_ms) =
                                                                draw_and_present(&d3d, s, fit_mode);
                                                            let displayed = record_present(
                                                                outcome,
                                                                lw_ms,
                                                                p_ms,
                                                                &mut present_calls,
                                                                &mut total_frames,
                                                                &mut fps_window_frames,
                                                                &mut failed_presents,
                                                                &mut missed_presents,
                                                                &mut lock_wait_sum_ms,
                                                                &mut lock_wait_max_ms,
                                                                &mut present_sum_ms,
                                                                &mut present_count_timed,
                                                                &mut present_max_ms,
                                                                &mut last_present_hr,
                                                                &mut last_present_instant,
                                                                false,
                                                            );
                                                            if displayed {
                                                                frozen_still = None;
                                                                finish_resume_timer(
                                                                    &mut awaiting_first_frame_after_resume,
                                                                    &mut last_resume_ms,
                                                                    &mut resume_max_ms,
                                                                    &mut time_to_first_frame_ms,
                                                                    &mut resume_count,
                                                                    &pending_resume_t0_bg,
                                                                );
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            Err(e) => {
                                                last_error = Some(e);
                                                awaiting_first_frame_after_resume = false;
                                                *pending_resume_t0_bg.lock() = None;
                                            }
                                        }
                                    }
                                } else {
                                    last_resume_was_cold = false;
                                }
                                loop_origin_instant = Instant::now();
                                loop_origin_pts = cur_pos_sec;
                                fps_window_start = Instant::now();
                                fps_window_frames = 0;
                                last_present_instant = Some(Instant::now());
                                if primary.is_some() && !prebuffer_started {
                                    if let Some(ref path) = cur_path {
                                        let my_gen =
                                            prebuffer_gen.fetch_add(1, Ordering::AcqRel) + 1;
                                        staged_cancel = Arc::new(AtomicBool::new(false));
                                        prebuffer_join = Some(spawn_prebuffer_worker(
                                            Arc::clone(&d3d),
                                            path.clone(),
                                            trim_start,
                                            Arc::clone(&staged_cancel),
                                            Arc::clone(&prebuffer_gen),
                                            my_gen,
                                            Arc::clone(&prebuffer_stale_dropped),
                                            Arc::clone(&staged),
                                        ));
                                        prebuffer_started = true;
                                    }
                                }
                            }
                        }
                        RenderCmd::Resize {
                            width: nw,
                            height: nh,
                        } => {
                            if nw > 0 && nh > 0 && (nw != d3d.width || nh != d3d.height) {
                                stop_prebuffer(
                                    &staged_cancel,
                                    &prebuffer_gen,
                                    &mut prebuffer_join,
                                    &staged,
                                );
                                prebuffer_started = false;
                                if let Ok(fresh) = create_d3d_context(hwnd, nw, nh) {
                                    primary = None;
                                    current_slot = None;
                                    frozen_still = None;
                                    d3d = Arc::new(fresh);
                                    if !paused {
                                        if let Some(ref p) = cur_path {
                                            if let Ok(dec) = open_decoder(&d3d, p) {
                                                unsafe {
                                                    let _ = lw_ff_seek(
                                                        dec.ptr,
                                                        cur_pos_sec.max(trim_start),
                                                    );
                                                }
                                                primary = Some(dec);
                                                if let Some(ref pdec) = primary {
                                                    decode_calls += 1;
                                                    if read_one_slot(&d3d, pdec, &mut current_slot)
                                                        .is_ok()
                                                    {
                                                        if let Some(ref s) = current_slot {
                                                            let (outcome, lw_ms, p_ms) =
                                                                draw_and_present(&d3d, s, fit_mode);
                                                            let _ = record_present(
                                                                outcome,
                                                                lw_ms,
                                                                p_ms,
                                                                &mut present_calls,
                                                                &mut total_frames,
                                                                &mut fps_window_frames,
                                                                &mut failed_presents,
                                                                &mut missed_presents,
                                                                &mut lock_wait_sum_ms,
                                                                &mut lock_wait_max_ms,
                                                                &mut present_sum_ms,
                                                                &mut present_count_timed,
                                                                &mut present_max_ms,
                                                                &mut last_present_hr,
                                                                &mut last_present_instant,
                                                                false,
                                                            );
                                                            loop_origin_instant = Instant::now();
                                                            loop_origin_pts = s.pts_sec;
                                                        }
                                                    }
                                                }
                                                unloaded = false;
                                                let my_gen =
                                                    prebuffer_gen.fetch_add(1, Ordering::AcqRel)
                                                        + 1;
                                                staged_cancel = Arc::new(AtomicBool::new(false));
                                                prebuffer_join = Some(spawn_prebuffer_worker(
                                                    Arc::clone(&d3d),
                                                    p.clone(),
                                                    trim_start,
                                                    Arc::clone(&staged_cancel),
                                                    Arc::clone(&prebuffer_gen),
                                                    my_gen,
                                                    Arc::clone(&prebuffer_stale_dropped),
                                                    Arc::clone(&staged),
                                                ));
                                                prebuffer_started = true;
                                            }
                                        }
                                    } else {
                                        unloaded = cur_path.is_some();
                                    }
                                }
                            }
                        }
                        RenderCmd::Stop => {
                            stop_prebuffer(
                                &staged_cancel,
                                &prebuffer_gen,
                                &mut prebuffer_join,
                                &staged,
                            );
                            primary = None;
                            current_slot = None;
                            frozen_still = None;
                            unloaded = false;
                            prebuffer_started = false;
                            awaiting_first_frame_after_resume = false;
                            *pending_resume_t0_bg.lock() = None;
                            cur_path = None;
                            paused = false;
                            pause_reason = None;
                            cur_pos_sec = 0.0;
                            unsafe {
                                let _g = d3d.lock.mutex.lock();
                                let clear = [0.0f32, 0.0, 0.0, 1.0];
                                d3d.context.ClearRenderTargetView(&d3d.rtv, &clear);
                                let _ = d3d.swapchain.Present(0, DXGI_PRESENT(0));
                            }
                        }
                        RenderCmd::Shutdown => {
                            should_exit = true;
                            break;
                        }
                    }
                    next_cmd = queue_bg.try_pop();
                }

                if should_exit {
                    break;
                }

                if primary.is_none() || paused {
                    continue;
                }

                renderer_ticks += 1;

                // Update FPS window.
                let elapsed = fps_window_start.elapsed().as_secs_f64();
                if elapsed >= 1.0 {
                    current_presented_fps = fps_window_frames as f64 / elapsed;
                    fps_window_frames = 0;
                    fps_window_start = Instant::now();
                }

                update_metrics(
                    &metrics_bg,
                    &primary,
                    paused,
                    &pause_reason,
                    &cur_path,
                    &decoder_name,
                    hw_accel,
                    &d3d.adapter_name,
                    source_w,
                    source_h,
                    source_fps,
                    current_presented_fps,
                    duration_sec,
                    cur_pos_sec,
                    total_frames,
                    decode_calls,
                    present_calls,
                    renderer_ticks,
                    dropped_frames,
                    failed_presents,
                    missed_presents,
                    steady_overruns,
                    decode_sum_ms,
                    decode_max_ms,
                    lock_wait_sum_ms,
                    lock_wait_max_ms,
                    present_sum_ms,
                    present_count_timed,
                    present_max_ms,
                    loop_boundary_sum_ms,
                    loop_boundary_max_ms,
                    last_resume_ms,
                    resume_max_ms,
                    resume_count,
                    time_to_first_frame_ms,
                    last_resume_was_cold,
                    &last_present_hr,
                    loop_count,
                    last_loop_gap_ms,
                    worst_loop_gap_ms,
                    &last_error,
                );

                // Decode next frame from primary decoder.
                let decode_t0 = Instant::now();
                decode_calls += 1;
                let read_res = {
                    let pdec = primary.as_ref().unwrap();
                    read_one_slot(&d3d, pdec, &mut current_slot)
                };
                let decode_ms = decode_t0.elapsed().as_secs_f64() * 1000.0;
                decode_sum_ms += decode_ms;
                if decode_ms > decode_max_ms {
                    decode_max_ms = decode_ms;
                }

                let hit_trim_end = match (trim_end, current_slot.as_ref()) {
                    (Some(end), Some(s)) => s.pts_sec >= end,
                    _ => false,
                };

                if read_res == Err(LW_ERR_EOF) || hit_trim_end {
                    let loop_t0 = Instant::now();
                    let mut swapped = false;
                    let pre = staged.lock().take();
                    if let Some(st) = pre {
                        current_slot = Some(st.first_slot);
                        primary = Some(st.decoder);
                        swapped = true;
                    } else if let Some(ref pdec) = primary {
                        unsafe {
                            let _ = lw_ff_seek(pdec.ptr, trim_start);
                        }
                        decode_calls += 1;
                        let dt0 = Instant::now();
                        let rr = read_one_slot(&d3d, pdec, &mut current_slot);
                        let d_ms = dt0.elapsed().as_secs_f64() * 1000.0;
                        decode_sum_ms += d_ms;
                        if d_ms > decode_max_ms {
                            decode_max_ms = d_ms;
                        }
                        if rr.is_ok() {
                            swapped = true;
                        }
                    }

                    if swapped {
                        let prev_present = last_present_instant;
                        if let Some(ref s) = current_slot {
                            // Pace the loop-boundary frame cleanly onto the source cadence so we
                            // never slam two back-to-back Present() calls into the flip queue.
                            let frame_period = Duration::from_secs_f64(
                                (1.0 / source_fps.max(1.0)).clamp(0.004, 0.25),
                            );
                            if let Some(prev) = prev_present {
                                let target = prev + frame_period;
                                let now_pre = Instant::now();
                                if target > now_pre {
                                    high_res_wait(timer, target.duration_since(now_pre));
                                }
                            }
                            let present_t0 = Instant::now();
                            let (outcome, lw_ms, p_ms) = draw_and_present(&d3d, s, fit_mode);
                            let displayed = record_present(
                                outcome,
                                lw_ms,
                                p_ms,
                                &mut present_calls,
                                &mut total_frames,
                                &mut fps_window_frames,
                                &mut failed_presents,
                                &mut missed_presents,
                                &mut lock_wait_sum_ms,
                                &mut lock_wait_max_ms,
                                &mut present_sum_ms,
                                &mut present_count_timed,
                                &mut present_max_ms,
                                &mut last_present_hr,
                                &mut last_present_instant,
                                true,
                            );
                            let now = Instant::now();
                            if displayed {
                                finish_resume_timer(
                                    &mut awaiting_first_frame_after_resume,
                                    &mut last_resume_ms,
                                    &mut resume_max_ms,
                                    &mut time_to_first_frame_ms,
                                    &mut resume_count,
                                    &pending_resume_t0_bg,
                                );
                                if let Some(prev) = prev_present {
                                    let gap_ms = now.duration_since(prev).as_secs_f64() * 1000.0;
                                    last_loop_gap_ms = gap_ms;
                                    if gap_ms > worst_loop_gap_ms {
                                        worst_loop_gap_ms = gap_ms;
                                    }
                                }
                            }
                            let lb_ms = present_t0.elapsed().as_secs_f64() * 1000.0
                                + loop_t0.elapsed().as_secs_f64() * 0.0;
                            loop_boundary_sum_ms += lb_ms;
                            if lb_ms > loop_boundary_max_ms {
                                loop_boundary_max_ms = lb_ms;
                            }
                            loop_count += 1;
                            loop_origin_pts = s.pts_sec;
                            cur_pos_sec = s.pts_sec;
                            loop_origin_instant = now;
                        }
                        if let Some(ref p) = cur_path {
                            stop_prebuffer(
                                &staged_cancel,
                                &prebuffer_gen,
                                &mut prebuffer_join,
                                &staged,
                            );
                            let my_gen = prebuffer_gen.fetch_add(1, Ordering::AcqRel) + 1;
                            staged_cancel = Arc::new(AtomicBool::new(false));
                            prebuffer_join = Some(spawn_prebuffer_worker(
                                Arc::clone(&d3d),
                                p.clone(),
                                trim_start,
                                Arc::clone(&staged_cancel),
                                Arc::clone(&prebuffer_gen),
                                my_gen,
                                Arc::clone(&prebuffer_stale_dropped),
                                Arc::clone(&staged),
                            ));
                            prebuffer_started = true;
                        }
                    } else {
                        last_error = Some("Failed to loop video stream.".to_string());
                        primary = None;
                    }
                    continue;
                }

                if read_res.is_err() {
                    dropped_frames += 1;
                    continue;
                }

                if let Some(ref s) = current_slot {
                    cur_pos_sec = s.pts_sec;
                    let frame_period =
                        Duration::from_secs_f64((1.0 / source_fps.max(1.0)).clamp(0.004, 0.25));
                    let pts_delta = (s.pts_sec - loop_origin_pts).max(0.0);
                    let target_time = loop_origin_instant + Duration::from_secs_f64(pts_delta);
                    let now = Instant::now();

                    if target_time > now {
                        let wait = target_time.duration_since(now);
                        high_res_wait(timer, wait);
                    } else {
                        let late = now.duration_since(target_time);
                        if late > frame_period.mul_f64(1.5) {
                            dropped_frames += 1;
                            if late > Duration::from_millis(250) {
                                loop_origin_instant = now;
                                loop_origin_pts = s.pts_sec;
                            }
                            continue;
                        }
                    }

                    // If a pause arrived while waiting, DO NOT present this frame!
                    if let Some(pending) = queue_bg.try_pop() {
                        let is_pause = matches!(pending, RenderCmd::SetPaused(true, _));
                        queue_bg.push(pending);
                        if is_pause {
                            continue;
                        }
                    }

                    let (outcome, lw_ms, p_ms) = draw_and_present(&d3d, s, fit_mode);
                    let displayed = record_present(
                        outcome,
                        lw_ms,
                        p_ms,
                        &mut present_calls,
                        &mut total_frames,
                        &mut fps_window_frames,
                        &mut failed_presents,
                        &mut missed_presents,
                        &mut lock_wait_sum_ms,
                        &mut lock_wait_max_ms,
                        &mut present_sum_ms,
                        &mut present_count_timed,
                        &mut present_max_ms,
                        &mut last_present_hr,
                        &mut last_present_instant,
                        true,
                    );
                    if decode_ms + p_ms > frame_period.as_secs_f64() * 1500.0 {
                        steady_overruns += 1;
                    }
                    if displayed {
                        finish_resume_timer(
                            &mut awaiting_first_frame_after_resume,
                            &mut last_resume_ms,
                            &mut resume_max_ms,
                            &mut time_to_first_frame_ms,
                            &mut resume_count,
                            &pending_resume_t0_bg,
                        );
                    }

                    if !prebuffer_started {
                        if let Some(ref p) = cur_path {
                            stop_prebuffer(
                                &staged_cancel,
                                &prebuffer_gen,
                                &mut prebuffer_join,
                                &staged,
                            );
                            let my_gen = prebuffer_gen.fetch_add(1, Ordering::AcqRel) + 1;
                            staged_cancel = Arc::new(AtomicBool::new(false));
                            prebuffer_join = Some(spawn_prebuffer_worker(
                                Arc::clone(&d3d),
                                p.clone(),
                                trim_start,
                                Arc::clone(&staged_cancel),
                                Arc::clone(&prebuffer_gen),
                                my_gen,
                                Arc::clone(&prebuffer_stale_dropped),
                                Arc::clone(&staged),
                            ));
                            prebuffer_started = true;
                        }
                    }
                }
            }

            stop_prebuffer(
                &staged_cancel,
                &prebuffer_gen,
                &mut prebuffer_join,
                &staged,
            );
            drop(primary);
            drop(current_slot);
            drop(frozen_still);
            if !timer.is_invalid() {
                unsafe {
                    let _ = windows::Win32::Foundation::CloseHandle(timer);
                }
            }
            ACTIVE_RENDERERS.fetch_sub(1, Ordering::SeqCst);
            metrics_bg.lock().active_renderers = ACTIVE_RENDERERS.load(Ordering::SeqCst);
            let _ = resize_swapchain;
        });

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                queue,
                metrics,
                pending_resume_t0,
                join: Some(join),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("Renderer thread terminated during initialization.".to_string()),
        }
    }

    pub fn send(&self, cmd: RenderCmd) {
        if let RenderCmd::SetPaused(p, ref reason) = cmd {
            let mut m = self.metrics.lock();
            let was_paused = m.paused;
            m.paused = p;
            m.pause_reason = if p { reason.clone() } else { None };
            if p {
                m.playing = false;
                m.presented_fps = 0.0;
                *self.pending_resume_t0.lock() = None;
            } else if was_paused {
                *self.pending_resume_t0.lock() = Some(Instant::now());
            }
        }
        self.queue.push(cmd);
    }

    pub fn metrics(&self) -> PlaybackMetrics {
        self.metrics.lock().clone()
    }
}

impl Drop for RendererHandle {
    fn drop(&mut self) {
        self.queue.push(RenderCmd::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}
