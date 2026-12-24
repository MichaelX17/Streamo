// Shaders del compositor multiplataforma (`wgpu` / WGSL) para Linux y Windows.
//
// Equivalente 1:1 del shader Metal: soporta capas de color sólido, BGRA8 y NV12
// (BT.601 / BT.709, rango vídeo o completo, Display P3 -> sRGB), filtro Lanczos-2
// para reducciones, recorte redondeado/circular con borde, sombra, máscara de
// persona, fundido vertical y salida directa a BGRA8 (preview) o planos NV12
// (programa Y + CbCr).

struct Uniforms {
    rect: vec4<f32>,   // esquinas en clip space: x0, y0 (arriba-izq), x1, y1 (abajo-der)
    color: vec4<f32>,  // color sólido (modo 0)
    decode: vec4<f32>, // y_offset, y_scale, c_scale, opacidad
    region: vec4<f32>, // parte visible de la textura (recorte): u0, v0, u1, v1
    modes: vec4<i32>,  // x: origen (0 color, 1 BGRA, 2 NV12), y: color origen (bit0 = BT.709, bit1 = P3),
                       // z: plano destino (0 = BGRA8, 1 = Y, 2 = CbCr), w: flags destino (bit0 = 709, bit1 = rango vídeo)
    shape: vec4<f32>,  // forma en px de destino: ancho, alto, radio de esquinas, grosor del borde
    quad: vec4<f32>,   // quad en px de destino: ancho, alto; sombra: desenfoque (px), opacidad
    border: vec4<f32>, // color del borde (rgb)
    fx: vec4<i32>,     // x: forma (1) o fundido vertical (2), y: máscara de persona, z: sombra, w: recorte de UV
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var smp: sampler;

@group(1) @binding(0) var tex0: texture_2d<f32>;
@group(1) @binding(1) var tex1: texture_2d<f32>;
@group(1) @binding(2) var person: texture_2d<f32>;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) local: vec2<f32>,
};

@vertex
fn layer_vertex(@builtin(vertex_index) vid: u32) -> VertexOut {
    var unit = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    );
    let p = unit[vid];
    var out: VertexOut;
    out.position = vec4<f32>(mix(u.rect.x, u.rect.z, p.x), mix(u.rect.y, u.rect.w, p.y), 0.0, 1.0);
    out.uv = mix(u.region.xy, u.region.zw, p);
    out.local = p;
    return out;
}

fn inside(uv: vec2<f32>, size: vec2<f32>) -> vec2<f32> {
    if (u.fx.w == 0) {
        return uv;
    }
    let half_texel = 0.5 / max(size, vec2<f32>(1.0));
    let mid = (u.region.xy + u.region.zw) * 0.5;
    let lo = min(u.region.xy + half_texel, mid);
    let hi = max(u.region.zw - half_texel, mid);
    return clamp(uv, lo, hi);
}

fn sample_filtered(t: texture_2d<f32>, uv: vec2<f32>) -> vec4<f32> {
    let size = vec2<f32>(textureDimensions(t));
    // Preview (z == 0) y croma 4:2:0 (z == 2): bilineal hardware (1 fetch vs 16-32).
    if (u.modes.z != 1) {
        return textureSampleLevel(t, smp, inside(uv, size), 0.0);
    }
    let dst_step = (u.region.zw - u.region.xy) / max(u.quad.xy, vec2<f32>(1.0));
    let scale = dst_step * size;
    // Reducciones suaves (incl. 1440p -> 1080p = 1.33x): bilineal hardware (1 fetch).
    if (max(scale.x, scale.y) <= 1.5) {
        return textureSampleLevel(t, smp, inside(uv, size), 0.0);
    }
    // Reducciones fuertes (>1.5x, p. ej. 4K -> 1080p o PiP): 2x2 bilineal (4 fetches en lugar de 16).
    let d = dst_step * 0.375;
    let s0 = textureSampleLevel(t, smp, inside(uv + vec2<f32>(-d.x, -d.y), size), 0.0);
    let s1 = textureSampleLevel(t, smp, inside(uv + vec2<f32>( d.x, -d.y), size), 0.0);
    let s2 = textureSampleLevel(t, smp, inside(uv + vec2<f32>(-d.x,  d.y), size), 0.0);
    let s3 = textureSampleLevel(t, smp, inside(uv + vec2<f32>( d.x,  d.y), size), 0.0);
    return (s0 + s1 + s2 + s3) * 0.25;
}

fn sample_bgra(t: texture_2d<f32>, uv: vec2<f32>) -> vec4<f32> {
    var sum = clamp(sample_filtered(t, uv), vec4<f32>(0.0), vec4<f32>(1.0));
    // Bit 2 de `u.modes.y`: fuente opaca (`BGRx` de PipeWire) sin bucle alfa en CPU.
    if ((u.modes.y & 4) != 0) {
        return vec4<f32>(sum.rgb, 1.0);
    }
    sum = vec4<f32>(min(sum.rgb, vec3<f32>(sum.a)), sum.a);
    return sum;
}

fn sample_luma(t: texture_2d<f32>, uv: vec2<f32>) -> f32 {
    return clamp(sample_filtered(t, uv).r, 0.0, 1.0);
}

fn rounded_box(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let r = clamp(radius, 0.0, min(half_size.x, half_size.y));
    let q = abs(p) - half_size + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn matte(uv: vec2<f32>) -> f32 {
    return smoothstep(0.3, 0.7, textureSampleLevel(person, smp, uv, 0.0).r);
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let safe = max(c, vec3<f32>(0.0));
    let hi = pow((safe + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    let lo = safe / 12.92;
    return select(hi, lo, safe <= vec3<f32>(0.04045));
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let clamped = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = 1.055 * pow(clamped, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    let lo = clamped * 12.92;
    return select(hi, lo, clamped <= vec3<f32>(0.0031308));
}

fn p3_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let lin = srgb_to_linear(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)));
    let out = vec3<f32>(
         1.2249401 * lin.r - 0.2249401 * lin.g,
        -0.0420569 * lin.r + 1.0420569 * lin.g,
        -0.0196376 * lin.r - 0.0786361 * lin.g + 1.0982737 * lin.b,
    );
    return linear_to_srgb(out);
}

fn to_target(rgb: vec3<f32>, alpha: f32) -> vec4<f32> {
    if (u.modes.z == 0) {
        return vec4<f32>(rgb, alpha);
    }
    let bt709 = (u.modes.w & 1) != 0;
    let video_range = (u.modes.w & 2) != 0;
    let k = select(vec3<f32>(0.299, 0.587, 0.114), vec3<f32>(0.2126, 0.7152, 0.0722), bt709);
    let luma = dot(k, rgb); // premultiplicada
    if (u.modes.z == 1) {
        let value = select(luma, (16.0 / 255.0) * alpha + luma * (219.0 / 255.0), video_range);
        return vec4<f32>(value, 0.0, 0.0, alpha);
    }
    let cb = (rgb.b - luma) / select(1.772, 1.8556, bt709);
    let cr = (rgb.r - luma) / select(1.402, 1.5748, bt709);
    let scale = select(1.0, 224.0 / 255.0, video_range);
    let center = select(0.5, 128.0 / 255.0, video_range);
    return vec4<f32>(center * alpha + cb * scale, center * alpha + cr * scale, 0.0, alpha);
}

@fragment
fn layer_fragment(in: VertexOut) -> @location(0) vec4<f32> {
    var opacity = u.decode.w;

    // Sombra: negro con la forma (o la silueta de la persona) desenfocada.
    if (u.fx.z == 1) {
        var a: f32;
        if (u.fx.y == 1) {
            let step = u.quad.z / max(u.quad.xy, vec2<f32>(1.0)) * (u.region.zw - u.region.xy);
            var sum: f32 = 0.0;
            for (var i: i32 = -1; i <= 1; i = i + 1) {
                for (var j: i32 = -1; j <= 1; j = j + 1) {
                    sum = sum + matte(in.uv + vec2<f32>(f32(i), f32(j)) * step);
                }
            }
            a = sum / 9.0;
        } else {
            let p = (in.local - vec2<f32>(0.5)) * u.quad.xy;
            let d = rounded_box(p, u.shape.xy * 0.5, u.shape.z);
            let blur = max(u.quad.z, 0.5);
            a = 1.0 - smoothstep(-blur, blur, d);
        }
        a = a * u.quad.w * opacity;
        return to_target(vec3<f32>(0.0), a);
    }

    // Color premultiplicado de la capa.
    var rgb: vec3<f32>;
    var alpha: f32;
    if (u.modes.x == 0) {
        rgb = u.color.rgb * opacity;
        alpha = opacity;
    } else if (u.modes.x == 1) {
        if (u.fx.x == 2) {
            opacity = opacity * smoothstep(0.0, 1.0, (in.local.y - u.shape.x) * u.shape.y);
        }
        var c = sample_bgra(tex0, in.uv);
        if ((u.modes.y & 2) != 0 && c.a > 0.0001) {
            c = vec4<f32>(p3_to_srgb(c.rgb / c.a) * c.a, c.a);
        }
        rgb = c.rgb * opacity;
        alpha = c.a * opacity;
    } else {
        let y = (sample_luma(tex0, in.uv) - u.decode.x) * u.decode.y;
        let c_center = select(0.5, 128.0 / 255.0, u.decode.x > 0.0);
        let c = (clamp(sample_filtered(tex1, in.uv).rg, vec2<f32>(0.0), vec2<f32>(1.0)) - vec2<f32>(c_center)) * u.decode.z;
        var v: vec3<f32>;
        if ((u.modes.y & 1) != 0) {
            v = vec3<f32>(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x);
        } else {
            v = vec3<f32>(y + 1.402 * c.y, y - 0.3441 * c.x - 0.7141 * c.y, y + 1.772 * c.x);
        }
        if ((u.modes.y & 2) != 0) {
            v = p3_to_srgb(v);
        }
        rgb = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0)) * opacity;
        alpha = opacity;
    }

    // Quitar el fondo: máscara de persona (no se aplica en LumaWipe, donde `person` es el mapa luma).
    if (u.fx.y == 1 && u.fx.x != 3) {
        let m = matte(in.uv);
        rgb = rgb * m;
        alpha = alpha * m;
    }

    // Barrido por luminancia (Luma Wipe): usa la textura `person` (R8) o un gradiente diagonal.
    if (u.fx.x == 3) {
        let luma_val = select(
            clamp((in.local.x + in.local.y) * 0.5, 0.0, 1.0),
            textureSampleLevel(person, smp, in.local, 0.0).r,
            u.fx.y == 1,
        );
        let soft = max(u.shape.y, 0.01);
        let edge = u.shape.x * (1.0 + soft);
        let w = 1.0 - smoothstep(edge - soft, edge, luma_val);
        rgb = rgb * w;
        alpha = alpha * w;
    }

    // Máscara redondeada o circular y borde (antialias de 1 px).
    if (u.fx.x == 1) {
        let p = (in.local - vec2<f32>(0.5)) * u.quad.xy;
        let d = rounded_box(p, u.shape.xy * 0.5, u.shape.z);
        let outer = clamp(0.5 - d, 0.0, 1.0);
        let bw = u.shape.w;
        if (bw > 0.0) {
            let inner = clamp(0.5 - (d + bw), 0.0, 1.0);
            let ring = outer - inner;
            rgb = rgb * inner + u.border.rgb * ring * opacity;
            alpha = alpha * inner + ring * opacity;
        } else {
            rgb = rgb * outer;
            alpha = alpha * outer;
        }
    }
    return to_target(rgb, alpha);
}
