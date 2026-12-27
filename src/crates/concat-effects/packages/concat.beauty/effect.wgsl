struct Params {
    smoothing: f32,
    whiten: f32,
    rosy: f32,
    skin_texture: f32,
    clarity: f32,
    eyes: f32,
    teeth: f32,
    slim: f32,
    chin: f32,
    big_eyes: f32,
    nose: f32,
    head: f32,
    face_x: f32,
    face_y: f32,
    face_size: f32,
}

// A portrait beauty pass drawn in the display encoding: skin detection in
// YCbCr, an edge-preserving blur that only softens skin, tonal lifts for
// whitening and a rosy glow, high-frequency texture and clarity restoration,
// local brightening for eyes and whitening for teeth, and a small liquid
// warp for the face silhouette and eyes. All of it is local maths, so it
// runs in real time and offline; no face model is required. The face centre
// and size are sliders because a talking head is not always centred.

/// Skin weight: the classic YCbCr skin box softened at its edges, with a
/// hue fallback for very pale or dark skin.
fn beauty_skin(rgb: vec3<f32>) -> f32 {
    let y = luma(rgb);
    let cb = (rgb.b - y) * 0.564 + 0.5;
    let cr = (rgb.r - y) * 0.713 + 0.5;
    let cb_w = smoothstep(0.265, 0.315, cb) * (1.0 - smoothstep(0.47, 0.535, cb));
    let cr_w = smoothstep(0.485, 0.535, cr) * (1.0 - smoothstep(0.665, 0.72, cr));
    let light = smoothstep(0.05, 0.14, y) * (1.0 - smoothstep(0.92, 0.99, y));
    let chroma = chroma_of(rgb);
    let colour = smoothstep(0.025, 0.075, chroma) * (1.0 - smoothstep(0.55, 0.78, chroma));
    let box = cb_w * cr_w * light * colour;
    let fallback = skin_mask(rgb) * smoothstep(0.04, 0.11, chroma) * light;
    return clamp(max(box, fallback * 0.72), 0.0, 1.0);
}

/// Edge-preserving blur: a 5 by 5 Gaussian whose taps are also weighted by
/// how close their colour is to the centre, so lashes, brows and lip edges
/// stay sharp while skin softens.
fn beauty_blur(uv: vec2<f32>, radius: f32, centre: vec3<f32>) -> vec3<f32> {
    let t = texel() * radius * 0.25;
    var sum = vec3<f32>(0.0);
    var total = 0.0;
    for (var y: i32 = -2; y <= 2; y++) {
        for (var x: i32 = -2; x <= 2; x++) {
            let offset = vec2<f32>(f32(x), f32(y));
            let c = sample(uv + offset * t).rgb;
            let d = c - centre;
            let spatial = 1.0 / (1.0 + 0.30 * dot(offset, offset));
            let range = exp(-dot(d, d) * 26.0);
            let w = spatial * range;
            sum += c * w;
            total += w;
        }
    }
    return sum / max(total, 1e-5);
}

/// Face coordinates in units of the face radius, corrected for aspect so
/// circles stay circular on a 16:9 canvas.
fn beauty_face(uv: vec2<f32>) -> vec2<f32> {
    let aspect = frame.size.x / max(frame.size.y, 1.0);
    let c = vec2<f32>(params.face_x / 100.0, params.face_y / 100.0);
    let r = max(params.face_size / 100.0, 0.05);
    return vec2<f32>((uv.x - c.x) * aspect / r, (uv.y - c.y) / r);
}

fn beauty_face_uv(p: vec2<f32>) -> vec2<f32> {
    let aspect = frame.size.x / max(frame.size.y, 1.0);
    let c = vec2<f32>(params.face_x / 100.0, params.face_y / 100.0);
    let r = max(params.face_size / 100.0, 0.05);
    return clamp(c + vec2<f32>(p.x / aspect, p.y) * r, vec2<f32>(0.0), vec2<f32>(1.0));
}

/// Magnify an oval around `centre` by `amount` 0..1: sampling closer to the
/// centre makes the feature larger.
fn beauty_eye_warp(p: vec2<f32>, centre: vec2<f32>, amount: f32) -> vec2<f32> {
    let d = p - centre;
    let fall = 1.0 - smoothstep(0.08, 0.30, length(d));
    return p - d * amount * fall;
}

/// Soft oval membership, 1 at the centre and 0 past the radii.
fn beauty_oval(p: vec2<f32>, centre: vec2<f32>, radii: vec2<f32>) -> f32 {
    return 1.0 - smoothstep(0.55, 1.0, length((p - centre) / radii));
}

fn effect(uv: vec2<f32>) -> vec4<f32> {
    let p0 = beauty_face(uv);
    var p = p0;

    // Smaller head: sample a little further from the centre across the face.
    if (params.head > 0.0) {
        let fall = 1.0 - smoothstep(1.05, 1.45, length(p));
        p *= 1.0 + params.head / 100.0 * 0.20 * fall;
    }

    // Slimmer cheeks: sample outward beside the lower face, pulling the sides
    // of the face inward.
    if (params.slim > 0.0) {
        let band = smoothstep(0.02, 0.30, p.y) * (1.0 - smoothstep(0.85, 1.18, p.y));
        let side = smoothstep(0.18, 0.62, abs(p.x)) * (1.0 - smoothstep(0.92, 1.30, abs(p.x)));
        p.x += sign(p.x) * params.slim / 100.0 * 0.26 * band * side;
    }

    // Tapered chin: a tighter push on the lower jaw.
    if (params.chin > 0.0) {
        let low = smoothstep(0.28, 0.55, p.y) * (1.0 - smoothstep(1.02, 1.36, p.y));
        let jaw = smoothstep(0.03, 0.30, abs(p.x)) * (1.0 - smoothstep(0.55, 0.98, abs(p.x)));
        p.x += sign(p.x) * params.chin / 100.0 * 0.20 * low * jaw;
    }

    // Slimmer nose: narrow strip either side of the bridge.
    if (params.nose > 0.0) {
        let bridge = smoothstep(-0.12, 0.05, p.y) * (1.0 - smoothstep(0.42, 0.64, p.y));
        let near = smoothstep(0.02, 0.14, abs(p.x)) * (1.0 - smoothstep(0.20, 0.36, abs(p.x)));
        p.x += sign(p.x) * params.nose / 100.0 * 0.10 * bridge * near;
    }

    // Bigger eyes: two ovals either side of the face centre.
    if (params.big_eyes > 0.0) {
        let amount = params.big_eyes / 100.0 * 0.42;
        p = beauty_eye_warp(p, vec2<f32>(-0.27, -0.08), amount);
        p = beauty_eye_warp(p, vec2<f32>(0.27, -0.08), amount);
    }

    let pt = beauty_face_uv(p);
    let src = sample(pt);
    let rgb = src.rgb;
    let skin = beauty_skin(src.rgb);
    var d = rgb;

    // Skin smoothing: edge-preserving blur scaled by strength, mixed only
    // where the pixel is skin.
    let s = params.smoothing / 100.0;
    if (s > 0.0) {
        let radius = 4.0 + 20.0 * s;
        let soft = beauty_blur(pt, radius, rgb);
        d = mix(d, soft, clamp(skin * s * 0.88, 0.0, 1.0));

        // Texture: put a little high-frequency detail back so the skin keeps
        // pores instead of turning to wax.
        let detail = rgb - soften(pt, 2.5);
        d += detail * skin * s * params.skin_texture / 100.0 * 0.85;
    }

    // Clarity: mild local contrast across the picture.
    let c = params.clarity / 100.0;
    if (c > 0.0) {
        let detail = d - soften(pt, 2.0);
        d += detail * (0.20 + 0.55 * skin) * c * 0.55;
    }

    // Whitening: lift skin toward white, easing saturation slightly.
    if (params.whiten > 0.0) {
        let w = params.whiten / 100.0 * skin;
        let lum = clamp(luma(d), 0.0, 1.0);
        d += vec3<f32>(1.0, 0.985, 0.965) * (1.0 - lum) * 0.22 * w;
        d = mix(d, vec3<f32>(luma(d)), 0.08 * w);
    }

    // Rosy glow: a warm pink touch in the midtones of the skin.
    if (params.rosy > 0.0) {
        let lum = luma(d);
        let mid = smoothstep(0.12, 0.42, lum) * (1.0 - smoothstep(0.72, 0.97, lum));
        d += vec3<f32>(0.11, 0.025, 0.05) * mid * (params.rosy / 100.0) * skin;
    }

    // Brighten eyes: lift and sharpen the dark parts of the two eye ovals.
    if (params.eyes > 0.0) {
        let eye_mask = max(
            beauty_oval(p0, vec2<f32>(-0.27, -0.08), vec2<f32>(0.12, 0.08)),
            beauty_oval(p0, vec2<f32>(0.27, -0.08), vec2<f32>(0.12, 0.08)),
        );
        if (eye_mask > 0.0) {
            let dark = 1.0 - smoothstep(0.32, 0.66, luma(d));
            let amount = params.eyes / 100.0 * eye_mask;
            d += d * amount * (0.10 + 0.18 * dark);
            d += (d - soften(pt, 1.2)) * amount * 0.55;
        }
    }

    // Whiten teeth: in the mouth oval, lift bright low-saturation pixels and
    // pull a little yellow out of them.
    if (params.teeth > 0.0) {
        let mouth = beauty_oval(p0, vec2<f32>(0.0, 0.48), vec2<f32>(0.26, 0.095));
        if (mouth > 0.0) {
            let bright = smoothstep(0.42, 0.72, luma(d));
            let neutral = 1.0 - smoothstep(0.10, 0.32, chroma_of(d));
            let mask = mouth * bright * neutral * params.teeth / 100.0;
            d += vec3<f32>(0.06, 0.065, 0.085) * mask;
            d = mix(d, vec3<f32>(luma(d)), 0.32 * mask);
        }
    }

    return vec4<f32>(d, src.a);
}