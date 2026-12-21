struct Params {
    hue: f32,
    range: f32,
    softness: f32,
    shift: f32,
    saturation: f32,
    lightness: f32,
    strength: f32,
}

// Hue in degrees (0..360), saturation and lightness in 0..1.
fn rgb_to_hsl(c: vec3<f32>) -> vec3<f32> {
    let mx = max(c.r, max(c.g, c.b));
    let mn = min(c.r, min(c.g, c.b));
    let delta = mx - mn;
    var h = 0.0;
    if (delta > 1e-5) {
        if (mx == c.r) {
            h = 60.0 * (c.g - c.b) / delta;
            if (h < 0.0) {
                h += 360.0;
            }
        } else if (mx == c.g) {
            h = 60.0 * ((c.b - c.r) / delta + 2.0);
        } else {
            h = 60.0 * ((c.r - c.g) / delta + 4.0);
        }
    }
    let l = (mx + mn) * 0.5;
    let denom = 1.0 - abs(2.0 * l - 1.0);
    let s = select(0.0, delta / max(denom, 1e-5), delta > 1e-5);
    return vec3<f32>(h, clamp(s, 0.0, 1.0), l);
}

fn hue_channel(p: f32, q: f32, t: f32) -> f32 {
    let x = t - floor(t);
    if (x < 1.0 / 6.0) {
        return p + (q - p) * 6.0 * x;
    }
    if (x < 0.5) {
        return q;
    }
    if (x < 2.0 / 3.0) {
        return p + (q - p) * (2.0 / 3.0 - x) * 6.0;
    }
    return p;
}

fn hsl_to_rgb(hsl: vec3<f32>) -> vec3<f32> {
    let h = hsl.x / 360.0;
    let s = hsl.y;
    let l = hsl.z;
    if (s <= 1e-6) {
        return vec3<f32>(l);
    }
    let q = select(l + s - l * s, l * (1.0 + s), l < 0.5);
    let p = 2.0 * l - q;
    return vec3<f32>(
        hue_channel(p, q, h + 1.0 / 3.0),
        hue_channel(p, q, h),
        hue_channel(p, q, h - 1.0 / 3.0),
    );
}

// Pick a band of hues around `params.hue`, feather its edge and grade only
// the pixels whose colour falls inside it. The work happens on the display
// level so the knobs line up with how the picture is seen; grey pixels have
// no hue weight, so neutral areas are never dragged into the selection.
fn effect(uv: vec2<f32>) -> vec4<f32> {
    let src = sample(uv);
    let d = clamp(to_display(src.rgb), vec3<f32>(0.0), vec3<f32>(1.0));
    let hsl = rgb_to_hsl(d);
    var distance = abs(hsl.x - params.hue);
    distance = min(distance, 360.0 - distance);
    let feather = max(1.0, params.softness / 100.0 * params.range);
    let band = 1.0 - smoothstep(params.range, params.range + feather, distance);
    let colour_weight = smoothstep(0.03, 0.18, hsl.y);
    let weight = band * colour_weight * params.strength / 100.0;
    if (weight <= 1e-5) {
        return vec4<f32>(src.rgb, src.a);
    }
    var shifted = hsl;
    shifted.x = hsl.x + params.shift;
    shifted.x = shifted.x - floor(shifted.x / 360.0) * 360.0;
    shifted.y = clamp(hsl.y * (1.0 + params.saturation / 100.0), 0.0, 1.0);
    shifted.z = clamp(hsl.z + params.lightness / 100.0 * 0.5, 0.0, 1.0);
    let graded = hsl_to_rgb(shifted);
    let mixed = mix(d, graded, weight);
    return vec4<f32>(from_display(mixed), src.a);
}