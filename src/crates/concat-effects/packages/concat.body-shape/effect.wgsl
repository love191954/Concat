struct Params {
    slim: f32,
    waist: f32,
    legs: f32,
    body_x: f32,
    waist_y: f32,
    leg_line: f32,
}

// Local body shaping in display space: horizontal liquid-resize bands for
// slimming and waist, and a vertical stretch below the leg split for longer
// legs. No body segmentation model is needed; the centre and split lines are
// sliders so the same maths fits an off-centre subject.

fn effect(uv: vec2<f32>) -> vec4<f32> {
    var p = uv;
    let cx = params.body_x / 100.0;
    let wy = params.waist_y / 100.0;
    let ly = params.leg_line / 100.0;

    // Longer legs: map the lower region back towards the split so the
    // content below it stretches downward.
    if (params.legs > 0.0 && p.y > ly) {
        let stretch = 1.0 + params.legs / 100.0 * 0.30;
        p.y = ly + (p.y - ly) / stretch;
    }

    let dx = p.x - cx;
    let side = smoothstep(0.02, 0.13, abs(dx));

    // Body slimming: a broad horizontal squeeze from shoulders to knees,
    // strongest beside the silhouette and fading out at the centre line.
    if (params.slim > 0.0) {
        let band = smoothstep(0.12, 0.28, p.y) * (1.0 - smoothstep(0.86, 1.0, p.y));
        let reach = 1.0 - smoothstep(0.32, 0.56, abs(dx));
        p.x += sign(dx) * params.slim / 100.0 * 0.050 * band * side * reach;
    }

    // Waist: a tighter pinch around the waist line.
    if (params.waist > 0.0) {
        let belt = 1.0 - smoothstep(0.03, 0.19, abs(p.y - wy));
        let pinch = smoothstep(0.02, 0.11, abs(dx)) * (1.0 - smoothstep(0.22, 0.44, abs(dx)));
        p.x += sign(dx) * params.waist / 100.0 * 0.065 * belt * pinch;
    }

    let c = sample(clamp(p, vec2<f32>(0.0), vec2<f32>(1.0)));
    return vec4<f32>(c.rgb, c.a);
}