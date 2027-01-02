//! Direct3D 11 hardware SwapChain (FLIP_DISCARD) + HLSL NV12/BGRA renderer with CAS sharpening
//! and an alpha-blended full-client UI overlay texture.

#![cfg(windows)]

use iscrcpy_core::t;
use iscrcpy_core::video::{DecodedFrame, PixelFormat};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC,
    D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_OP_ADD, D3D11_BLEND_SRC_ALPHA, D3D11_BUFFER_DESC,
    D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE, D3D11_RENDER_TARGET_BLEND_DESC,
    D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV, D3D11_TEXTURE2D_DESC,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT, D3D11CreateDeviceAndSwapChain,
    ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM,
    DXGI_MODE_DESC, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
    IDXGISwapChain,
};
use windows::core::PCSTR;

const HLSL_SRC: &str = r#"
struct VSOut {
    float4 pos : SV_POSITION;
    float2 uv  : TEXCOORD0;
};

cbuffer Params : register(b0) {
    float2 g_texel;
    float  g_sharp;
    float  g_pad;
};

VSOut vs_main(uint vid : SV_VertexID) {
    VSOut o;
    float2 pos = float2((vid == 2) ? 3.0 : -1.0, (vid == 1) ? 3.0 : -1.0);
    o.pos = float4(pos, 0.0, 1.0);
    o.uv  = float2((pos.x + 1.0) * 0.5, (1.0 - pos.y) * 0.5);
    return o;
}

Texture2D<float>  texY    : register(t0);
Texture2D<float2> texUV   : register(t1);
Texture2D<float4> texBgra : register(t0);
SamplerState      samp    : register(s0);

float3 nv12_at(float2 uv) {
    float y  = texY.Sample(samp, uv).r;
    float2 chroma = texUV.Sample(samp, uv).rg - float2(0.5, 0.5);
    // BT.709 limited-range (video) -> full-range RGB.
    float yv = max(y - (16.0 / 255.0), 0.0) * 1.16438356;
    float r  = yv + 1.79274107 * chroma.y;
    float g  = yv - 0.21324861 * chroma.x - 0.53290933 * chroma.y;
    float b  = yv + 2.11240179 * chroma.x;
    return saturate(float3(r, g, b));
}

float3 cas(float2 uv, float3 center) {
    if (g_sharp <= 0.001) return center;
    float3 n = nv12_at(uv + float2(0.0, -g_texel.y));
    float3 s = nv12_at(uv + float2(0.0,  g_texel.y));
    float3 w = nv12_at(uv + float2(-g_texel.x, 0.0));
    float3 e = nv12_at(uv + float2( g_texel.x, 0.0));
    float3 blur = (n + s + w + e) * 0.25;
    // Soft-clamped unsharp mask approximating AMD CAS: sharpen but avoid haloing.
    float3 diff = center - blur;
    float peak = max(abs(diff.r), max(abs(diff.g), abs(diff.b)));
    float limit = max(1.0 - peak, 0.0) * 0.6 + 0.4;
    return saturate(center + diff * g_sharp * 0.85 * limit);
}

float4 ps_nv12(VSOut i) : SV_TARGET {
    float3 c = nv12_at(i.uv);
    return float4(cas(i.uv, c), 1.0);
}

float4 ps_bgra(VSOut i) : SV_TARGET {
    return float4(texBgra.Sample(samp, i.uv).rgb, 1.0);
}

float4 ps_overlay(VSOut i) : SV_TARGET {
    return texBgra.Sample(samp, i.uv);
}
"#;

/// Screen-space viewport rectangle inside the client area (used for exact mouse->iOS mapping).
#[derive(Debug, Clone, Copy)]
pub struct ViewportRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// How the video frame is mapped into the client area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ScaleMode {
    /// Keep full frame visible with letterbox bars (default).
    Fit,
    /// Fill the entire client area, cropping overflowing edges.
    Fill,
    /// 1:1 physical pixels (centered, cropped if larger than window).
    OneToOne,
}

struct Nv12Textures {
    width: u32,
    height: u32,
    y_tex: ID3D11Texture2D,
    y_srv: ID3D11ShaderResourceView,
    uv_tex: ID3D11Texture2D,
    uv_srv: ID3D11ShaderResourceView,
}

struct BgraTexture {
    width: u32,
    height: u32,
    tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
}

pub struct D3D11Renderer {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain,
    rtv: Option<ID3D11RenderTargetView>,
    vs: ID3D11VertexShader,
    ps_nv12: ID3D11PixelShader,
    ps_bgra: ID3D11PixelShader,
    ps_overlay: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    blend_alpha: ID3D11BlendState,
    params_cb: ID3D11Buffer,
    pub client_w: u32,
    pub client_h: u32,
    frame_w: u32,
    frame_h: u32,
    nv12: Option<Nv12Textures>,
    bgra: Option<BgraTexture>,
    overlay: Option<BgraTexture>,
    last_format: Option<PixelFormat>,
    pub scale_mode: ScaleMode,
    pub sharpen: f32,
    top_inset: f32,
    pub viewport: ViewportRect,
}

fn compile_shader(entry: &str, target: &str) -> Result<ID3DBlob, String> {
    let mut blob: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let entry_c = std::ffi::CString::new(entry).unwrap();
    let target_c = std::ffi::CString::new(target).unwrap();
    unsafe {
        let hr = D3DCompile(
            HLSL_SRC.as_ptr() as *const _,
            HLSL_SRC.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry_c.as_ptr() as *const u8),
            PCSTR(target_c.as_ptr() as *const u8),
            0,
            0,
            &mut blob,
            Some(&mut err),
        );
        if let Err(e) = hr {
            let msg = err
                .map(|b| {
                    let s = std::slice::from_raw_parts(
                        b.GetBufferPointer() as *const u8,
                        b.GetBufferSize(),
                    );
                    String::from_utf8_lossy(s).into_owned()
                })
                .unwrap_or_default();
            return Err(t!("D3DCompile({}) 失败: {} {}", entry, e, msg));
        }
    }
    blob.ok_or_else(|| t!("D3DCompile({}) 未返回字节码", entry))
}

impl D3D11Renderer {
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self, String> {
        let w = width.max(1);
        let h = height.max(1);

        let sc_desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Width: w,
                Height: h,
                RefreshRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                ..Default::default()
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            OutputWindow: hwnd,
            Windowed: true.into(),
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Flags: 0,
        };

        let mut device: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        let mut swap_chain: Option<IDXGISwapChain> = None;
        let levels = [D3D_FEATURE_LEVEL_11_0];

        unsafe {
            D3D11CreateDeviceAndSwapChain(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&sc_desc),
                Some(&mut swap_chain),
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .map_err(|e| t!("D3D11CreateDeviceAndSwapChain 失败: {}", e))?;
        }

        let device = device.ok_or("D3D11 device is null")?;
        let ctx = ctx.ok_or("D3D11 context is null")?;
        let swap_chain = swap_chain.ok_or("DXGI swap chain is null")?;

        let vs_blob = compile_shader("vs_main", "vs_5_0")?;
        let ps_nv12_blob = compile_shader("ps_nv12", "ps_5_0")?;
        let ps_bgra_blob = compile_shader("ps_bgra", "ps_5_0")?;
        let ps_overlay_blob = compile_shader("ps_overlay", "ps_5_0")?;

        let mut vs: Option<ID3D11VertexShader> = None;
        let mut ps_nv12: Option<ID3D11PixelShader> = None;
        let mut ps_bgra: Option<ID3D11PixelShader> = None;
        let mut ps_overlay: Option<ID3D11PixelShader> = None;
        let mut sampler: Option<ID3D11SamplerState> = None;
        let mut blend_alpha: Option<ID3D11BlendState> = None;
        let mut params_cb: Option<ID3D11Buffer> = None;

        unsafe {
            device
                .CreateVertexShader(
                    std::slice::from_raw_parts(
                        vs_blob.GetBufferPointer() as *const u8,
                        vs_blob.GetBufferSize(),
                    ),
                    None,
                    Some(&mut vs),
                )
                .map_err(|e| format!("CreateVertexShader: {e}"))?;
            device
                .CreatePixelShader(
                    std::slice::from_raw_parts(
                        ps_nv12_blob.GetBufferPointer() as *const u8,
                        ps_nv12_blob.GetBufferSize(),
                    ),
                    None,
                    Some(&mut ps_nv12),
                )
                .map_err(|e| format!("CreatePixelShader(nv12): {e}"))?;
            device
                .CreatePixelShader(
                    std::slice::from_raw_parts(
                        ps_bgra_blob.GetBufferPointer() as *const u8,
                        ps_bgra_blob.GetBufferSize(),
                    ),
                    None,
                    Some(&mut ps_bgra),
                )
                .map_err(|e| format!("CreatePixelShader(bgra): {e}"))?;
            device
                .CreatePixelShader(
                    std::slice::from_raw_parts(
                        ps_overlay_blob.GetBufferPointer() as *const u8,
                        ps_overlay_blob.GetBufferSize(),
                    ),
                    None,
                    Some(&mut ps_overlay),
                )
                .map_err(|e| format!("CreatePixelShader(overlay): {e}"))?;

            let samp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            device
                .CreateSamplerState(&samp_desc, Some(&mut sampler))
                .map_err(|e| format!("CreateSamplerState: {e}"))?;

            let blend_desc = D3D11_BLEND_DESC {
                RenderTarget: [D3D11_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: true.into(),
                    SrcBlend: D3D11_BLEND_SRC_ALPHA,
                    DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                    BlendOp: D3D11_BLEND_OP_ADD,
                    SrcBlendAlpha: D3D11_BLEND_SRC_ALPHA,
                    DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                    BlendOpAlpha: D3D11_BLEND_OP_ADD,
                    RenderTargetWriteMask: 0x0F,
                }; 8],
                ..Default::default()
            };
            device
                .CreateBlendState(&blend_desc, Some(&mut blend_alpha))
                .map_err(|e| format!("CreateBlendState: {e}"))?;

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: 16,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            device
                .CreateBuffer(&cb_desc, None, Some(&mut params_cb))
                .map_err(|e| format!("CreateBuffer(constants): {e}"))?;
        }

        let mut renderer = Self {
            device,
            ctx,
            swap_chain,
            rtv: None,
            vs: vs.unwrap(),
            ps_nv12: ps_nv12.unwrap(),
            ps_bgra: ps_bgra.unwrap(),
            ps_overlay: ps_overlay.unwrap(),
            sampler: sampler.unwrap(),
            blend_alpha: blend_alpha.unwrap(),
            params_cb: params_cb.unwrap(),
            client_w: w,
            client_h: h,
            frame_w: w,
            frame_h: h,
            nv12: None,
            bgra: None,
            overlay: None,
            last_format: None,
            scale_mode: ScaleMode::Fit,
            sharpen: 0.35,
            top_inset: 0.0,
            viewport: ViewportRect {
                x: 0.0,
                y: 0.0,
                w: w as f32,
                h: h as f32,
            },
        };
        renderer.create_rtv()?;
        Ok(renderer)
    }

    fn create_rtv(&mut self) -> Result<(), String> {
        unsafe {
            let back_buf: ID3D11Texture2D = self
                .swap_chain
                .GetBuffer(0)
                .map_err(|e| format!("GetBuffer(0): {e}"))?;
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            self.device
                .CreateRenderTargetView(&back_buf, None, Some(&mut rtv))
                .map_err(|e| format!("CreateRenderTargetView: {e}"))?;
            self.rtv = rtv;
        }
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if width == self.client_w && height == self.client_h {
            return;
        }
        self.client_w = width;
        self.client_h = height;
        unsafe {
            self.ctx.OMSetRenderTargets(None, None);
            self.rtv = None;
            if self
                .swap_chain
                .ResizeBuffers(0, width, height, DXGI_FORMAT_B8G8R8A8_UNORM, Default::default())
                .is_ok()
            {
                let _ = self.create_rtv();
            }
        }
        self.recompute_viewport();
    }

    pub fn set_scale_mode(&mut self, mode: ScaleMode) {
        if self.scale_mode != mode {
            self.scale_mode = mode;
            self.recompute_viewport();
        }
    }

    /// Reserve the custom title-bar height at the top of the client area.
    pub fn set_top_inset(&mut self, inset: f32) {
        let inset = inset.max(0.0);
        if (self.top_inset - inset).abs() > 0.5 {
            self.top_inset = inset;
            self.recompute_viewport();
        }
    }

    fn recompute_viewport(&mut self) {
        let cw = self.client_w.max(1) as f32;
        let ch = self.client_h.max(1) as f32;
        let fw = self.frame_w.max(1) as f32;
        let fh = self.frame_h.max(1) as f32;
        let inset = self.top_inset.clamp(0.0, (ch - 1.0).max(0.0));
        let avail_h = (ch - inset).max(1.0);

        let scale = match self.scale_mode {
            ScaleMode::Fit => (cw / fw).min(avail_h / fh),
            ScaleMode::Fill => (cw / fw).max(avail_h / fh),
            ScaleMode::OneToOne => 1.0,
        };
        let vw = (fw * scale).round().max(1.0);
        let vh = (fh * scale).round().max(1.0);
        let vx = ((cw - vw) * 0.5).floor();
        let vy = inset + ((avail_h - vh) * 0.5).floor();
        self.viewport = ViewportRect {
            x: vx,
            y: vy,
            w: vw,
            h: vh,
        };
    }

    fn create_dynamic_tex(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView), String> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .map_err(|e| format!("CreateTexture2D: {e}"))?;
            let tex = tex.unwrap();
            let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                    },
                },
            };
            self.device
                .CreateShaderResourceView(&tex, Some(&srv_desc), Some(&mut srv))
                .map_err(|e| format!("CreateShaderResourceView: {e}"))?;
            Ok((tex, srv.unwrap()))
        }
    }

    fn upload_plane(
        &self,
        tex: &ID3D11Texture2D,
        src: &[u8],
        src_stride: usize,
        row_bytes: usize,
        rows: usize,
    ) {
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .ctx
                .Map(tex, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .is_ok()
            {
                let dst_pitch = mapped.RowPitch as usize;
                let dst_base = mapped.pData as *mut u8;
                for y in 0..rows {
                    let s_off = y * src_stride;
                    if s_off + row_bytes > src.len() {
                        break;
                    }
                    std::ptr::copy_nonoverlapping(
                        src.as_ptr().add(s_off),
                        dst_base.add(y * dst_pitch),
                        row_bytes,
                    );
                }
                self.ctx.Unmap(tex, 0);
            }
        }
    }

    /// Upload a new decoded video frame onto GPU dynamic textures.
    pub fn upload_frame(&mut self, frame: &DecodedFrame) {
        if frame.width == 0 || frame.height == 0 {
            return;
        }
        if self.frame_w != frame.width || self.frame_h != frame.height {
            self.frame_w = frame.width;
            self.frame_h = frame.height;
            self.recompute_viewport();
        }
        match frame.format {
            PixelFormat::Nv12 => {
                let need_alloc = self
                    .nv12
                    .as_ref()
                    .map(|t| t.width != frame.width || t.height != frame.height)
                    .unwrap_or(true);
                if need_alloc {
                    let uv_w = (frame.width / 2).max(1);
                    let uv_h = (frame.height / 2).max(1);
                    if let (Ok((y_tex, y_srv)), Ok((uv_tex, uv_srv))) = (
                        self.create_dynamic_tex(frame.width, frame.height, DXGI_FORMAT_R8_UNORM),
                        self.create_dynamic_tex(uv_w, uv_h, DXGI_FORMAT_R8G8_UNORM),
                    ) {
                        self.nv12 = Some(Nv12Textures {
                            width: frame.width,
                            height: frame.height,
                            y_tex,
                            y_srv,
                            uv_tex,
                            uv_srv,
                        });
                    }
                }
                if let Some(t) = &self.nv12 {
                    let stride = frame.stride as usize;
                    let w = frame.width as usize;
                    let h = frame.height as usize;
                    let uv_base = stride * h;
                    self.upload_plane(&t.y_tex, &frame.data, stride, w, h);
                    if uv_base < frame.data.len() {
                        self.upload_plane(&t.uv_tex, &frame.data[uv_base..], stride, w, h / 2);
                    }
                    self.last_format = Some(PixelFormat::Nv12);
                }
            }
            PixelFormat::Bgra => {
                let need_alloc = self
                    .bgra
                    .as_ref()
                    .map(|t| t.width != frame.width || t.height != frame.height)
                    .unwrap_or(true);
                if need_alloc {
                    if let Ok((tex, srv)) = self.create_dynamic_tex(
                        frame.width,
                        frame.height,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                    ) {
                        self.bgra = Some(BgraTexture {
                            width: frame.width,
                            height: frame.height,
                            tex,
                            srv,
                        });
                    }
                }
                if let Some(t) = &self.bgra {
                    let row_bytes = (frame.width * 4) as usize;
                    self.upload_plane(
                        &t.tex,
                        &frame.data,
                        frame.stride as usize,
                        row_bytes,
                        frame.height as usize,
                    );
                    self.last_format = Some(PixelFormat::Bgra);
                }
            }
        }
    }

    /// Upload the full-client BGRA overlay (straight alpha) for the next render.
    pub fn set_overlay(&mut self, width: u32, height: u32, pixels: &[u8]) {
        if width == 0 || height == 0 || pixels.len() < (width * height * 4) as usize {
            return;
        }
        let need_alloc = self
            .overlay
            .as_ref()
            .map(|t| t.width != width || t.height != height)
            .unwrap_or(true);
        if need_alloc {
            if let Ok((tex, srv)) =
                self.create_dynamic_tex(width, height, DXGI_FORMAT_B8G8R8A8_UNORM)
            {
                self.overlay = Some(BgraTexture {
                    width,
                    height,
                    tex,
                    srv,
                });
            }
        }
        if let Some(t) = &self.overlay {
            self.upload_plane(
                &t.tex,
                pixels,
                (width * 4) as usize,
                (width * 4) as usize,
                height as usize,
            );
        }
    }

    #[allow(dead_code)]
    pub fn clear_overlay(&mut self) {
        let _ = self.overlay.take();
    }

    fn upload_params(&self) {
        let texel_x = 1.0f32 / self.frame_w.max(1) as f32;
        let texel_y = 1.0f32 / self.frame_h.max(1) as f32;
        let mut bytes = [0u8; 16];
        bytes[0..4].copy_from_slice(&texel_x.to_le_bytes());
        bytes[4..8].copy_from_slice(&texel_y.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.sharpen.clamp(0.0, 1.0).to_le_bytes());
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .ctx
                .Map(&self.params_cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .is_ok()
            {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.pData as *mut u8, 16);
                self.ctx.Unmap(&self.params_cb, 0);
            }
        }
    }

    /// Render the latest uploaded GPU texture into the swap chain and present with zero vsync stall.
    pub fn render(&self) {
        let Some(rtv) = &self.rtv else {
            return;
        };
        self.upload_params();
        unsafe {
            let clear = [0.06f32, 0.08, 0.11, 1.0];
            self.ctx.ClearRenderTargetView(rtv, &clear);
            self.ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            self.ctx
                .OMSetBlendState(None, None, 0xFFFF_FFFF);

            let vp = D3D11_VIEWPORT {
                TopLeftX: self.viewport.x,
                TopLeftY: self.viewport.y,
                Width: self.viewport.w,
                Height: self.viewport.h,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.ctx.RSSetViewports(Some(&[vp]));
            self.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.ctx.VSSetShader(&self.vs, None);
            self.ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.ctx
                .PSSetConstantBuffers(0, Some(&[Some(self.params_cb.clone())]));

            match self.last_format {
                Some(PixelFormat::Nv12) => {
                    if let Some(t) = &self.nv12 {
                        self.ctx.PSSetShader(&self.ps_nv12, None);
                        self.ctx.PSSetShaderResources(
                            0,
                            Some(&[Some(t.y_srv.clone()), Some(t.uv_srv.clone())]),
                        );
                        self.ctx.Draw(3, 0);
                    }
                }
                Some(PixelFormat::Bgra) => {
                    if let Some(t) = &self.bgra {
                        self.ctx.PSSetShader(&self.ps_bgra, None);
                        self.ctx
                            .PSSetShaderResources(0, Some(&[Some(t.srv.clone())]));
                        self.ctx.Draw(3, 0);
                    }
                }
                None => {}
            }

            if let Some(ov) = &self.overlay {
                let full = D3D11_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: self.client_w.max(1) as f32,
                    Height: self.client_h.max(1) as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                };
                self.ctx.RSSetViewports(Some(&[full]));
                self.ctx.PSSetShader(&self.ps_overlay, None);
                self.ctx
                    .PSSetShaderResources(0, Some(&[Some(ov.srv.clone())]));
                self.ctx
                    .OMSetBlendState(Some(&self.blend_alpha), None, 0xFFFF_FFFF);
                self.ctx.Draw(3, 0);
                self.ctx.OMSetBlendState(None, None, 0xFFFF_FFFF);
            }

            let _ = self.swap_chain.Present(0, Default::default());
        }
    }
}
