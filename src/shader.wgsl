// Draws the image quad. The image texture holds premultiplied alpha. Filter by zoom:
//   mode 0: reduction - trilinear from box filtered mipmaps
//   mode 1: enlargement - Catmull-Rom bicubic (9 bilinear taps)
//   mode 2: pixel art enlargement - sharp bilinear (square pixels, antialiased edges)
//   mode 3: 1:1 - exact texels
//   mode 4: overlay - exact texels, no checkerboard
//   mode 5: enlargement - AMD FSR 1 (EASU edge-adaptive upscaling, then RCAS sharpening)
// On an HDR window (scRGB: linear light, 1.0 = SDR white) the result is converted to linear
// light, gain maps brighten it, and linear light textures are used as they are.
struct U {
    rect: vec4<f32>,      // x0, y0, x1, y1 in window pixels
    viewport: vec2<f32>,
    tex_size: vec2<f32>,
    zoom: f32,
    mode: u32,
    lod: f32,
    checker: f32,   // checkerboard square size behind transparent parts, 0 = none
    orient: u32,    // bits 0-1: rotation in 90° steps clockwise, bit 2: flipped horizontally
    alpha: f32,     // opacity (slideshow fade)
    hdr: u32,       // bit 0: HDR window, bit 1: linear light texture, bit 2: gain map
    weight: f32,    // how much of the gain map to apply
    headroom: f32,  // screen peak / SDR white
    sdr_white: f32, // HDR window: the value of SDR white (scRGB 1.0 is 80 nits)
    sharpen: f32,   // FSR 1: RCAS sharpening, 0 = none, 1 = full
    pad: f32,
    gain_min: vec4<f32>,
    gain_max: vec4<f32>,
    gain_gamma: vec4<f32>,
    offset_sdr: vec4<f32>,
    offset_hdr: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var s_lin: sampler;
@group(0) @binding(3) var s_near: sampler;
@group(0) @binding(4) var gain: texture_2d<f32>;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VOut {
    var corners = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
        vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0));
    let c = corners[i];
    let px = mix(u.rect.xy, u.rect.zw, c);
    var o: VOut;
    o.pos = vec4(px.x / u.viewport.x * 2.0 - 1.0, 1.0 - px.y / u.viewport.y * 2.0, 0.0, 1.0);
    // orientation: flip in display space, then rotate
    var d = c;
    if (u.orient & 4u) != 0u { d.x = 1.0 - d.x; }
    switch u.orient & 3u {
        case 1u: { o.uv = vec2(d.y, 1.0 - d.x); }
        case 2u: { o.uv = vec2(1.0 - d.x, 1.0 - d.y); }
        case 3u: { o.uv = vec2(1.0 - d.y, d.x); }
        default: { o.uv = d; }
    }
    return o;
}

fn bicubic(uv: vec2<f32>) -> vec4<f32> {
    let sz = u.tex_size;
    let sp = uv * sz;
    let tc = floor(sp - 0.5) + 0.5;
    let f = sp - tc;
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let w12 = w1 + w2;
    let t0 = (tc - 1.0) / sz;
    let t3 = (tc + 2.0) / sz;
    let t12 = (tc + w2 / w12) / sz;
    var r = textureSampleLevel(tex, s_lin, vec2(t0.x, t0.y), 0.0) * w0.x * w0.y;
    r += textureSampleLevel(tex, s_lin, vec2(t12.x, t0.y), 0.0) * w12.x * w0.y;
    r += textureSampleLevel(tex, s_lin, vec2(t3.x, t0.y), 0.0) * w3.x * w0.y;
    r += textureSampleLevel(tex, s_lin, vec2(t0.x, t12.y), 0.0) * w0.x * w12.y;
    r += textureSampleLevel(tex, s_lin, vec2(t12.x, t12.y), 0.0) * w12.x * w12.y;
    r += textureSampleLevel(tex, s_lin, vec2(t3.x, t12.y), 0.0) * w3.x * w12.y;
    r += textureSampleLevel(tex, s_lin, vec2(t0.x, t3.y), 0.0) * w0.x * w3.y;
    r += textureSampleLevel(tex, s_lin, vec2(t12.x, t3.y), 0.0) * w12.x * w3.y;
    r += textureSampleLevel(tex, s_lin, vec2(t3.x, t3.y), 0.0) * w3.x * w3.y;
    // the bicubic overshoot may not make a colour brighter than its coverage allows
    let a = clamp(r.a, 0.0, 1.0);
    return vec4(clamp(r.rgb, vec3(0.0), vec3(a)), a);
}

// Square pixels: each image pixel is drawn in one colour; only the last screen pixel at its
// edge blends with the neighbour (antialiasing at non-integer zoom).
fn sharp_pixels(uv: vec2<f32>) -> vec4<f32> {
    let px = uv * u.tex_size;
    let fl = floor(px);
    let d = px - fl - 0.5;                       // distance from the pixel centre (-0.5..0.5)
    let inner = max(0.5 - 0.5 / u.zoom, 0.0);    // part of the pixel without blending
    let f = (d - clamp(d, vec2(-inner), vec2(inner))) * u.zoom + 0.5;
    return textureSampleLevel(tex, s_lin, (fl + f) / u.tex_size, 0.0);
}

// ---- AMD FSR 1 (FidelityFX Super Resolution 1.0) ----
// EASU and RCAS from ffx_fsr1.h, ported to WGSL. Its licence:
//
// Copyright (c) 2021 Advanced Micro Devices, Inc. All rights reserved.
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
// THE SOFTWARE.
//
// The port: Works on premultiplied colour (alpha is
// filtered with the same weights) and directly at the screen pixel being drawn: no extra pass.

fn texel(c: vec2<i32>) -> vec4<f32> {
    let m = vec2<i32>(u.tex_size) - 1;
    return textureLoad(tex, clamp(c, vec2(0), m), 0);
}

fn easu_luma(c: vec4<f32>) -> f32 {
    return c.b * 0.5 + (c.r * 0.5 + c.g);
}

// direction and length of the edge at one of the four central texels
fn easu_set(dir: ptr<function, vec2<f32>>, len: ptr<function, f32>, w: f32,
            la: f32, lb: f32, lc: f32, ld: f32, le: f32) {
    let dc = ld - lc;
    let cb = lc - lb;
    var lenx = max(abs(dc), abs(cb));
    lenx = select(0.0, 1.0 / lenx, lenx > 0.0);
    let dirx = ld - lb;
    (*dir).x += dirx * w;
    lenx = clamp(abs(dirx) * lenx, 0.0, 1.0);
    *len += lenx * lenx * w;
    let ec = le - lc;
    let ca = lc - la;
    var leny = max(abs(ec), abs(ca));
    leny = select(0.0, 1.0 / leny, leny > 0.0);
    let diry = le - la;
    (*dir).y += diry * w;
    leny = clamp(abs(diry) * leny, 0.0, 1.0);
    *len += leny * leny * w;
}

fn easu_tap(ac: ptr<function, vec4<f32>>, aw: ptr<function, f32>, off: vec2<f32>, dir: vec2<f32>,
            len: vec2<f32>, lob: f32, clp: f32, c: vec4<f32>) {
    var v = vec2(off.x * dir.x + off.y * dir.y, off.x * -dir.y + off.y * dir.x) * len;
    let d2 = min(dot(v, v), clp);
    var wb = 0.4 * d2 - 1.0;
    var wa = lob * d2 - 1.0;
    wb *= wb;
    wa *= wa;
    wb = 25.0 / 16.0 * wb - (25.0 / 16.0 - 1.0);
    let w = wb * wa;
    *ac += c * w;
    *aw += w;
}

// EASU at texture coordinate uv
fn easu(uv: vec2<f32>) -> vec4<f32> {
    var pp = uv * u.tex_size - 0.5;
    let fp = floor(pp);
    pp -= fp;
    let o = vec2<i32>(fp);
    //    b c
    //  e f g h
    //  i j k l
    //    n o
    let b = texel(o + vec2(0, -1));
    let c = texel(o + vec2(1, -1));
    let e = texel(o + vec2(-1, 0));
    let f = texel(o);
    let g = texel(o + vec2(1, 0));
    let h = texel(o + vec2(2, 0));
    let i = texel(o + vec2(-1, 1));
    let j = texel(o + vec2(0, 1));
    let k = texel(o + vec2(1, 1));
    let l = texel(o + vec2(2, 1));
    let n = texel(o + vec2(0, 2));
    let oo = texel(o + vec2(1, 2));
    let bl = easu_luma(b); let cl = easu_luma(c); let el = easu_luma(e); let fl = easu_luma(f);
    let gl = easu_luma(g); let hl = easu_luma(h); let il = easu_luma(i); let jl = easu_luma(j);
    let kl = easu_luma(k); let ll = easu_luma(l); let nl = easu_luma(n); let ol = easu_luma(oo);
    var dir = vec2(0.0);
    var len = 0.0;
    easu_set(&dir, &len, (1.0 - pp.x) * (1.0 - pp.y), bl, el, fl, gl, jl);
    easu_set(&dir, &len, pp.x * (1.0 - pp.y), cl, fl, gl, hl, kl);
    easu_set(&dir, &len, (1.0 - pp.x) * pp.y, fl, il, jl, kl, nl);
    easu_set(&dir, &len, pp.x * pp.y, gl, jl, kl, ll, ol);
    let dir2 = dir * dir;
    var dirr = dir2.x + dir2.y;
    let zro = dirr < 1.0 / 32768.0;
    dirr = select(inverseSqrt(dirr), 1.0, zro);
    dir.x = select(dir.x, 1.0, zro);
    dir *= dirr;
    len = len * 0.5;
    len *= len;
    let stretch = dot(dir, dir) / max(abs(dir.x), abs(dir.y));
    let len2 = vec2(1.0 + (stretch - 1.0) * len, 1.0 - 0.5 * len);
    let lob = 0.5 + ((1.0 / 4.0 - 0.04) - 0.5) * len;
    let clp = 1.0 / lob;
    let mn = min(min(f, g), min(j, k));
    let mx = max(max(f, g), max(j, k));
    var ac = vec4(0.0);
    var aw = 0.0;
    easu_tap(&ac, &aw, vec2(0.0, -1.0) - pp, dir, len2, lob, clp, b);
    easu_tap(&ac, &aw, vec2(1.0, -1.0) - pp, dir, len2, lob, clp, c);
    easu_tap(&ac, &aw, vec2(-1.0, 1.0) - pp, dir, len2, lob, clp, i);
    easu_tap(&ac, &aw, vec2(0.0, 1.0) - pp, dir, len2, lob, clp, j);
    easu_tap(&ac, &aw, vec2(0.0, 0.0) - pp, dir, len2, lob, clp, f);
    easu_tap(&ac, &aw, vec2(-1.0, 0.0) - pp, dir, len2, lob, clp, e);
    easu_tap(&ac, &aw, vec2(1.0, 1.0) - pp, dir, len2, lob, clp, k);
    easu_tap(&ac, &aw, vec2(2.0, 1.0) - pp, dir, len2, lob, clp, l);
    easu_tap(&ac, &aw, vec2(2.0, 0.0) - pp, dir, len2, lob, clp, h);
    easu_tap(&ac, &aw, vec2(1.0, 0.0) - pp, dir, len2, lob, clp, g);
    easu_tap(&ac, &aw, vec2(1.0, 2.0) - pp, dir, len2, lob, clp, oo);
    easu_tap(&ac, &aw, vec2(0.0, 2.0) - pp, dir, len2, lob, clp, n);
    let r = min(mx, max(mn, ac / aw));
    return vec4(min(r.rgb, vec3(r.a)), r.a);
}

const RCAS_LIMIT: f32 = 0.25 - 1.0 / 16.0;

// RCAS: sharpens the enlarged result using its four screen neighbours (uv_dx, uv_dy: one
// screen pixel in texture coordinates). Colours up to 1.0 (not for linear HDR textures).
fn fsr(uv: vec2<f32>, uv_dx: vec2<f32>, uv_dy: vec2<f32>) -> vec4<f32> {
    let e = easu(uv);
    if u.sharpen <= 0.0 { return e; }
    let b = easu(uv - uv_dy).rgb;
    let d = easu(uv - uv_dx).rgb;
    let f = easu(uv + uv_dx).rgb;
    let h = easu(uv + uv_dy).rgb;
    let mn4 = min(min(b, d), min(f, h));
    let mx4 = max(max(b, d), max(f, h));
    let hit_min = min(mn4, e.rgb) / (4.0 * mx4);
    let hit_max = (1.0 - max(mx4, e.rgb)) / (4.0 * mn4 - 4.0);
    let lobe3 = max(-hit_min, hit_max);
    // u.sharpen 1 = FSR's sharpness 0 (strongest); NaN from 0/0 on flat black becomes 0
    var lobe = max(-RCAS_LIMIT, min(max(lobe3.r, max(lobe3.g, lobe3.b)), 0.0)) * u.sharpen;
    lobe = select(lobe, 0.0, lobe != lobe);
    let rgb = (lobe * (b + d + f + h) + e.rgb) / (4.0 * lobe + 1.0);
    return vec4(clamp(rgb, vec3(0.0), vec3(e.a)), e.a);
}

fn sample(uv: vec2<f32>, uv_dx: vec2<f32>, uv_dy: vec2<f32>) -> vec4<f32> {
    switch u.mode {
        case 5u: {
            if (u.hdr & 2u) != 0u { return easu(uv); } // linear light: no sharpening
            return fsr(uv, uv_dx, uv_dy);
        }
        case 1u: { return bicubic(uv); }
        case 2u: { return sharp_pixels(uv); }
        case 3u: { return textureSampleLevel(tex, s_near, uv, 0.0); }
        default: { return textureSampleLevel(tex, s_lin, uv, u.lod); }
    }
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3(2.4)), c / 12.92, c <= vec3(0.04045));
}

// premultiplied sRGB to premultiplied linear light
fn to_linear(c: vec4<f32>) -> vec4<f32> {
    if c.a <= 0.0 { return vec4(0.0); }
    return vec4(srgb_to_linear(clamp(c.rgb / c.a, vec3(0.0), vec3(1.0))) * c.a, c.a);
}

// SDR (linear, straight alpha) brightened by the gain map (ISO 21496-1 / Ultra HDR)
fn apply_gain(sdr: vec3<f32>, uv: vec2<f32>) -> vec3<f32> {
    let g = textureSampleLevel(gain, s_lin, uv, 0.0).rgb;
    let boost = mix(u.gain_min.rgb, u.gain_max.rgb, pow(g, 1.0 / u.gain_gamma.rgb));
    return max((sdr + u.offset_sdr.rgb) * exp2(boost * u.weight) - u.offset_hdr.rgb, vec3(0.0));
}

// highlights above what the screen shows are compressed instead of clipped
fn fit_headroom(c: vec3<f32>) -> vec3<f32> {
    let peak = max(u.headroom, 1.0);
    let knee = 0.75 * peak;
    let m = max(c.r, max(c.g, c.b));
    if m <= knee { return c; }
    let over = m - knee;
    let room = peak - knee;
    let squeezed = knee + room * over / (over + room);
    return c * (squeezed / m);
}

// output with premultiplied alpha (the window itself may be see-through)
@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    // one screen pixel in texture coordinates (for FSR's sharpening)
    let uv_dx = dpdx(in.uv);
    let uv_dy = dpdy(in.uv);
    let hdr = (u.hdr & 1u) != 0u;
    let linear_tex = (u.hdr & 2u) != 0u;
    if u.mode == 4u {
        // overlay (menu) or transition layer: exact pixels, already premultiplied
        let o = textureSampleLevel(tex, s_near, in.uv, 0.0);
        if hdr && !linear_tex {
            let l = to_linear(o);
            return vec4(l.rgb * u.sdr_white, l.a);
        }
        return o;
    }
    var c = sample(in.uv, uv_dx, uv_dy);
    if hdr {
        if linear_tex {
            if c.a > 0.0 { c = vec4(fit_headroom(c.rgb / c.a) * c.a, c.a); }
        } else {
            c = to_linear(c);
            if (u.hdr & 4u) != 0u && c.a > 0.0 {
                c = vec4(apply_gain(c.rgb / c.a, in.uv) * c.a, c.a);
            }
        }
    }
    if u.checker > 0.0 {
        let q = floor(in.pos.xy / u.checker);
        let light = (i32(q.x) + i32(q.y)) % 2 == 0;
        var chk = select(vec3(0.4), vec3(0.6), light);
        if hdr { chk = srgb_to_linear(chk); }
        c = vec4(chk * (1.0 - c.a) + c.rgb, 1.0);
    }
    if hdr { c = vec4(c.rgb * u.sdr_white, c.a); }
    return c * u.alpha;
}
