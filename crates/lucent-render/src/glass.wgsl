// WGSL port of src/components/LiquidGlassCanvas.tsx (WebGL2). Same passes, same constants:
//   fs_down / fs_up   dual-Kawase pyramid (the BGRA swizzle is gone: a Bgra8Unorm texture samples as RGBA)
//   fs_gauss          separable 1 + 2x12 tap Gaussian at half resolution
//   fs_composite      the deformed capsule SDF: meniscus refraction, prism rim, droplet, Fresnel, veil, shadow
// Every texture is non-sRGB, so all maths runs on gamma-encoded values exactly like the WebGL canvas.
// Orientation: `uv` is top-left origin (wgpu). The composite flips it to GL's bottom-left `uv_gl` so `p.y`
// still points up (top lip, sheen, drop shadow below); the texture side of that flip is folded into
// `inner` (its y scale is negative), so `frost(uv)` / `clear(uv)` read the same texels as WebGL did.

struct VsOut {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
}

// One oversized triangle covering clip space.
@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VsOut {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    var o: VsOut;
    o.pos = vec4f(p, 0.0, 1.0);
    o.uv = vec2f(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return o;
}

// ------------------------------------------------------------------ blur passes

struct BlurU {
    halfpixel: vec2f, // 0.5 / input size
    offset: f32,      // Kawase offset in half texels
    sigma: f32,       // Gaussian sigma in taps
    dir: vec2f,       // Gaussian texel step along one axis
    _pad: vec2f,
}

@group(0) @binding(0) var t_in: texture_2d<f32>;
@group(0) @binding(1) var s_lin: sampler;
@group(0) @binding(2) var<uniform> bu: BlurU;

fn tap(uv: vec2f) -> vec4f {
    return textureSampleLevel(t_in, s_lin, uv, 0.0);
}

@fragment
fn fs_down(v: VsOut) -> @location(0) vec4f {
    let hp = bu.halfpixel * bu.offset;
    var sum = tap(v.uv) * 4.0;
    sum += tap(v.uv - hp);
    sum += tap(v.uv + hp);
    sum += tap(v.uv + vec2f(hp.x, -hp.y));
    sum += tap(v.uv - vec2f(hp.x, -hp.y));
    return vec4f(sum.rgb / 8.0, 1.0);
}

@fragment
fn fs_up(v: VsOut) -> @location(0) vec4f {
    let hp = bu.halfpixel * bu.offset;
    var sum = tap(v.uv + vec2f(-hp.x * 2.0, 0.0));
    sum += tap(v.uv + vec2f(-hp.x, hp.y)) * 2.0;
    sum += tap(v.uv + vec2f(0.0, hp.y * 2.0));
    sum += tap(v.uv + vec2f(hp.x, hp.y)) * 2.0;
    sum += tap(v.uv + vec2f(hp.x * 2.0, 0.0));
    sum += tap(v.uv + vec2f(hp.x, -hp.y)) * 2.0;
    sum += tap(v.uv + vec2f(0.0, -hp.y * 2.0));
    sum += tap(v.uv + vec2f(-hp.x, -hp.y)) * 2.0;
    return sum / 12.0;
}

@fragment
fn fs_gauss(v: VsOut) -> @location(0) vec4f {
    var sum = tap(v.uv);
    var wsum = 1.0;
    let k = -0.5 / (bu.sigma * bu.sigma);
    for (var i = 1; i <= 12; i++) {
        let x = f32(i);
        let w = exp(k * x * x);
        sum += (tap(v.uv + bu.dir * x) + tap(v.uv - bu.dir * x)) * w;
        wsum += 2.0 * w;
    }
    return sum / wsum;
}

// ------------------------------------------------------------------ composite

struct CompU {
    size: vec2f,  // canvas size in device px
    pad: vec2f,   // device px of empty canvas left/right (x) and above/below (y) the pill
    inner: vec4f, // pill rect inside the captured frame: xy = offset, zw = scale (uv; y scale negative)
    tint: vec4f,  // veil colour + base opacity
    body: vec4f,  // rgb = solid theme surface, w = pure (1 = flat body)
    amb0: vec4f,  // live ambient palette (rgb), [0] tints highlights
    amb1: vec4f,
    amb2: vec4f,
    p0: vec4f,    // radius, dpr, refract, clarity
    p1: vec4f,    // rim, vibrancy, lum, hoverActive
    p2: vec4f,    // hoverX, hoverY, hoverVel, hoverRadius
    p3: vec4f,    // edgeDir, ambientMix, tintFill, music wave amplitude
    geo: vec4f,   // pill half extents (device px), pill centre minus the clipped viewport's centre (GL px)
    blob: vec4f,  // metaball centre from the pill centre (GL px), radius, smooth-union width; r = 0: none
    fx: vec4f,    // opacity, hollow (1 = hairline only, « Transparent »), drop half-width, music wave phase
}

@group(0) @binding(0) var t_blur: texture_2d<f32>;  // frosted desktop
@group(0) @binding(1) var t_sharp: texture_2d<f32>; // first pyramid level: barely blurred, seen through the rim
@group(0) @binding(2) var s_comp: sampler;
@group(0) @binding(3) var<uniform> cu: CompU;

fn u_radius() -> f32 { return cu.p0.x; }
fn u_dpr() -> f32 { return cu.p0.y; }
fn u_refract() -> f32 { return cu.p0.z; }
fn u_clarity() -> f32 { return cu.p0.w; }
fn u_rim() -> f32 { return cu.p1.x; }
fn u_vibrancy() -> f32 { return cu.p1.y; }
fn u_lum() -> f32 { return cu.p1.z; }
fn u_hoverActive() -> f32 { return cu.p1.w; }
fn u_hoverX() -> f32 { return cu.p2.x; }
fn u_hoverY() -> f32 { return cu.p2.y; }
fn u_hoverVel() -> f32 { return cu.p2.z; }
fn u_hoverRadius() -> f32 { return cu.p2.w; }
fn u_edgeDir() -> f32 { return cu.p3.x; }
fn u_ambientMix() -> f32 { return cu.p3.y; }
fn u_tintFill() -> f32 { return cu.p3.z; }

// GLSL pow(0, y) is 0 in practice; WGSL leaves it to exp2(y * log2(x)), so keep the base positive.
fn pw(x: f32, y: f32) -> f32 {
    return pow(max(x, 1e-6), y);
}

// One layer of the music tint (ellipse 42% x 150% of the resting pill, clear at 72%).
fn ambLayer(uv: vec2f, cx: f32, k: f32) -> f32 {
    return k * max(0.0, 1.0 - length((uv - vec2f(cx, 0.5)) / vec2f(0.42, 1.5)) / 0.72);
}

fn sdRoundedBox(p: vec2f, b: vec2f, r: f32) -> f32 {
    // Apple continuous corner (squircle): a superellipse (n = 5) over 1.528 r instead of a circle over r, easing back
    // to a circle as the shape becomes a pill (no room for the longer corner).
    let m = min(b.x, b.y);
    let t = clamp((m - r) / max(0.528 * r, 1e-4), 0.0, 1.0);
    let n = 2.0 + 3.0 * t;
    let k = r * (1.0 + 0.528 * t);
    let q = abs(p) - b + k;
    let a = max(q, vec2f(0.0)) / max(k, 1e-4);
    let corner = k * pow(pow(a.x, n) + pow(a.y, n) + 1e-12, 1.0 / n);
    return select(length(max(q, vec2f(0.0))), corner, k > 1e-3) + min(max(q.x, q.y), 0.0) - k;
}

// Pill-space uv -> captured-frame uv (the frame has a capture margin around the pill).
fn frost(uv: vec2f) -> vec3f { return textureSampleLevel(t_blur, s_comp, cu.inner.xy + uv * cu.inner.zw, 0.0).rgb; }
fn clearTex(uv: vec2f) -> vec3f { return textureSampleLevel(t_sharp, s_comp, cu.inner.xy + uv * cu.inner.zw, 0.0).rgb; }

fn sigma() -> f32 { return max(u_hoverRadius(), 1.0); }
// Cursor x in canvas-centred device px.
fn cursorX() -> f32 { return u_hoverX() - cu.pad.x - cu.geo.x; }

// Outward swell of the rim (device px): Gaussian droplet minus a wider Gaussian (capillary pinches);
// the motion leans it.
fn dropletPx(x: f32) -> f32 {
    let dx = x - cursorX();
    let lean = clamp(u_hoverVel() / 1400.0, -1.0, 1.0);
    // Clamped: D3D's tanh is (e^2x - 1) / (e^2x + 1), NaN past x ≈ 44 (inf / inf). A droplet resting far from a
    // column (no cursor yet: x = -10065) made the whole capsule SDF NaN and painted the pad as a solid band.
    let R = sigma() * (1.0 - 0.3 * lean * tanh(clamp(1.5 * dx / sigma(), -8.0, 8.0)));
    let u2 = dx * dx / (R * R);
    return u_hoverActive() * u_dpr() * (13.71 * exp(-0.5 * u2) - 5.21 * exp(-0.125 * u2));
}

// The music wave along the whole capsule. Faded over the rounded ends.
fn wavePx(x: f32, hp: vec2f) -> f32 {
    let amp = cu.p3.w;
    if (amp <= 0.0) {
        return 0.0;
    }
    let dpr = u_dpr();
    let ph = cu.fx.w;
    // Mirrored from the centre like an audio waveform: tallest in the middle, spiky crests falling off to the ends.
    // Smooth |x| (rounded over ~40 px): a plain abs made a sharp kink, a spike, right in the middle.
    let ax = sqrt(x * x / (dpr * dpr) + 1600.0);
    // Wide, soft crests (smooth sines, no cusps): a relaxed swell rather than a tight comb.
    let w1 = 0.5 + 0.5 * sin(ax / 30.0 - 2.3 * ph);
    let w2 = 0.5 + 0.5 * sin(ax / 62.0 + 1.1 * ph);
    let spikes = 0.6 * w1 * w1 + 0.4 * w2;
    let env = 0.15 + 0.85 * exp(-pow(abs(x) / (0.38 * hp.x), 2.0));
    let ends = smoothstep(hp.x, hp.x - 1.5 * hp.y, abs(x));
    // Levels off at 18 px: the window has 23 px of room above the glass, and a louder song was cut flat at its top.
    let raw = amp * 30.0 * spikes * env * ends;
    return dpr * 18.0 * tanh(clamp(raw / 18.0, 0.0, 8.0));
}

// The capsule deformed by the droplet and the music wave. hp = resting half extents.
fn sdPill(p: vec2f, hp: vec2f, r: f32) -> f32 {
    let b = dropletPx(p.x) + wavePx(p.x, hp);
    let riding = smoothstep(0.1, 0.9, -u_hoverY());
    let bc = b * (1.0 - 0.25 * riding);
    let be = b * 0.32 * riding;
    let bTop = select(be, bc, u_edgeDir() > 0.0);
    let bBot = select(bc, be, u_edgeDir() > 0.0);
    let cx = cursorX();
    let reach = 2.5 * sigma();
    let sR = u_hoverActive() * 3.0 * u_dpr() * smoothstep(hp.x - reach, hp.x, cx);
    let sL = u_hoverActive() * 3.0 * u_dpr() * smoothstep(hp.x - reach, hp.x, -cx);
    let hb = vec2f(hp.x + 0.5 * (sL + sR), hp.y + 0.5 * (bTop + bBot));
    let c = vec2f(0.5 * (sR - sL), 0.5 * (bTop - bBot));
    return sdRoundedBox(p - c, hb, clamp(r + 0.5 * (bTop + bBot), 0.0, hb.y));
}

// Polynomial smooth minimum (Quilez): the neck between the capsule and a widget drop pulled off / merged back.
fn smin(a: f32, b: f32, k: f32) -> f32 {
    let h = clamp(0.5 + 0.5 * (b - a) / max(k, 1e-4), 0.0, 1.0);
    return mix(b, a, h) - k * h * (1.0 - h);
}

// The capsule, plus the widget drop while one is added or removed.
fn sdShape(p: vec2f, hp: vec2f, r: f32) -> f32 {
    let d = sdPill(p, hp, r);
    if (cu.blob.z <= 0.0) {
        return d;
    }
    let drop = sdRoundedBox(p - cu.blob.xy, vec2f(cu.blob.z + cu.fx.z, cu.blob.z), cu.blob.z);
    return smin(d, drop, cu.blob.w);
}

@fragment
fn fs_composite(v: VsOut) -> @location(0) vec4f {
    let uv_gl = vec2f(v.uv.x, 1.0 - v.uv.y);
    let dpr = u_dpr();
    let half_size = cu.size * 0.5;
    let hp = cu.geo.xy;
    let pill_size = hp * 2.0;
    let p = uv_gl * cu.size - half_size - cu.geo.zw;
    let r = min(u_radius(), min(hp.x, hp.y));
    let d = sdShape(p, hp, r);
    // Near a widget drop the glass turns thick crystal, like the reference: deep lens, wide prism, bright rim.
    let dd = sdRoundedBox(p - cu.blob.xy, vec2f(cu.blob.z + cu.fx.z, cu.blob.z), cu.blob.z);
    let dropW = step(0.001, cu.blob.z) * (1.0 - smoothstep(0.0, 14.0 * dpr, dd));

    // Outward unit normal from the SDF gradient (follows the droplet's curve).
    let e = vec2f(1.0, 0.0);
    var n = vec2f(sdShape(p + e.xy, hp, r) - sdShape(p - e.xy, hp, r), sdShape(p + e.yx, hp, r) - sdShape(p - e.yx, hp, r));
    n = normalize(n + vec2f(1e-6));

    let dxc = p.x - cursorX();
    let prox = u_hoverActive() * exp(-0.5 * dxc * dxc / (sigma() * sigma()));
    let puv = (p + hp) / pill_size;

    // Curved meniscus: glass height rises from 0 at the rim to 1 on the flat, 24px in.
    // Fast zero-trig Snell's Law rim curve (ior ≈ 1.48): sharp optical lens wall at the edge, calm interior.
    let s = clamp(-d / (24.0 * dpr * (1.0 + 0.5 * dropW)), 0.0, 1.0);
    let h = sqrt(max(0.0, 1.0 - (1.0 - s) * (1.0 - s)));
    let rimF = 1.0 - h;
    let xR = 1.0 - s;
    let x2 = xR * xR;
    let bend = x2 * x2 * (0.28 + 0.72 * x2 * x2);

    // Rays through the tilted rim bend inward, so the rim shows the desktop further inside.
    var uv = puv - n * bend * max(u_refract(), 14.0 * dpr * dropW) * (1.0 + 0.35 * prox + 1.6 * dropW) / pill_size;
    let dropC = (cu.blob.xy + hp) / pill_size;
    uv = dropC + (uv - dropC) * (1.0 - 0.22 * dropW * h);

    // Liquid lens under the cursor: radial magnification toward the droplet centre.
    let lensCenter = vec2f((u_hoverX() - cu.pad.x) / pill_size.x, 0.5);
    let toC = uv - lensCenter;
    let lens = 0.12 * prox * (1.0 - 0.5 * clamp(length(toC * vec2f(pill_size.x / pill_size.y, 1.0)) * 0.5, 0.0, 1.0));
    uv = lensCenter + toC * (1.0 - lens);

    // Prism rim: R and B pulled apart along the normal, outermost 4px bevel only, none under the droplet.
    let bevel2 = smoothstep(-mix(4.0, 12.0, dropW) * dpr, 0.0, d);
    let disp = n * mix(0.0024 * (1.0 - prox), 0.009, dropW) * bevel2 * vec2f(1.0, pill_size.x / pill_size.y);
    let centreSharp = 0.55 * (1.0 - smoothstep(0.4, 0.8, u_lum()));
    let sharpMix = u_clarity() * mix(centreSharp, 1.0, pw(rimF, 0.8));
    var col: vec3f;
    col.r = mix(frost(uv + disp).r, clearTex(uv + disp).r, sharpMix);
    col.g = mix(frost(uv).g, clearTex(uv).g, sharpMix);
    col.b = mix(frost(uv - disp).b, clearTex(uv - disp).b, sharpMix);

    // Vibrancy: luminance-preserving saturation boost.
    let luma = dot(col, vec3f(0.2126, 0.7152, 0.0722));
    col = max(mix(vec3f(luma), col, u_vibrancy()), vec3f(0.0));

    // Adaptive veil: on dark/colourful scenes keep the original subtle dark veil + faint white lift.
    // On bright/white windows (`bright > 0`), add a light cool-ice optical body tint (~0.88 over #FFFFFF,
    // no white lift) so pure-white (1.0) diagonal glare arcs, curved top sheen and bottom caustic shine
    // brighter than the glass body instead of clipping to flat white.
    let bright = smoothstep(0.45, 0.95, u_lum());
    let darkVeil = 0.07 * smoothstep(0.35, 0.95, u_lum()) + 0.04 * smoothstep(0.55, 0.98, luma);
    let veil = clamp(0.26 * cu.tint.a + darkVeil * (1.0 - 0.55 * bright), 0.0, 0.9);
    col = mix(col, cu.tint.rgb, veil);
    col = mix(col, vec3f(0.22, 0.27, 0.34), 0.11 * bright * (1.0 - u_ambientMix()));
    col = mix(col, vec3f(1.0), (0.02 + 0.2 * cu.tint.a) * (1.0 - smoothstep(0.35, 0.85, u_lum())));

    // Chosen glass tint sweeping left -> right across the palette.
    let sweep = mix(mix(cu.amb0.rgb, cu.amb1.rgb, clamp(puv.x * 2.0, 0.0, 1.0)), cu.amb2.rgb, clamp(puv.x * 2.0 - 1.0, 0.0, 1.0));
    col = mix(col, mix(col * sweep * 1.7, sweep, 0.5), 0.6 * u_tintFill());

    // Soft inner ambient shadow, heavier along the bottom (cylindrical meniscus depth above the caustic).
    let innerSh = smoothstep(-16.0 * dpr, 0.0, d);
    col *= 1.0 - (0.07 + 0.06 * bright) * innerSh * innerSh * (0.55 + 0.45 * clamp(-n.y, 0.0, 1.0));

    let amb = cu.amb0.rgb;
    let hl = mix(vec3f(1.0), amb, 0.62 * u_ambientMix());
    col += amb * pw(rimF, 2.0) * 0.14 * u_ambientMix();

    let top = smoothstep(0.0, 0.95, n.y);
    let bottom = smoothstep(0.25, 0.9, -n.y);
    // Double-angle (2*theta) diagonal studio glare + opposite angular dark refraction edge (O(1), zero trig):
    // Top-left & bottom-right shoulders catch bright glare; opposite arcs carry a soft dark refraction edge.
    let n2 = vec2f(n.x * n.x - n.y * n.y, 2.0 * n.x * n.y);
    let phase = dot(n2, vec2f(-0.45, -0.89));
    let glareAng = pw(clamp(0.5 + 0.5 * phase, 0.0, 1.0), 1.6);
    let darkAng = smoothstep(-0.15, 0.85, -phase);
    // Layer 2: thick-glass top lip lit from above.
    let fresnel = smoothstep(-2.6 * dpr, -1.0 * dpr, d) * (1.0 - smoothstep(-0.6 * dpr, 0.1 * dpr, d));
    col = mix(col, hl, pw(rimF, 1.3) * top * (1.0 - fresnel) * (0.34 + 0.22 * bright) * u_rim());
    // Polished cylindrical sheen over the upper half of the glass.
    col = mix(col, hl, smoothstep(0.0, 1.0, p.y / hp.y) * (1.0 - fresnel) * (0.11 + 0.10 * bright) * u_rim());
    // Caustic along the bottom inside edge.
    col = mix(col, hl, pw(rimF, 1.6) * bottom * (1.0 - fresnel) * (0.14 + 0.28 * bright) * u_rim());
    // Layer 1: bright diagonal specular glare arc along the curved rim.
    let glareBand = pw(rimF, 2.4);
    let rimStr = (0.18 + 0.34 * top + 0.12 * bottom) * (1.0 + 1.6 * dropW);
    col = mix(col, hl, min(fresnel * max(u_rim(), dropW) * rimStr + glareBand * glareAng * 0.78 * bright * u_rim(), 1.0));
    // Angular dark refraction edge on the arcs opposite the glare (+ subtle silhouette hairline on bright windows).
    let edgeBand = 1.0 - smoothstep(0.5 * dpr, 2.8 * dpr, -d);
    let outerHair = smoothstep(-0.6 * dpr, 0.0, d) * (1.0 - smoothstep(0.1 * dpr, 0.8 * dpr, d));
    let darkEdge = (edgeBand * darkAng * 0.22 + outerHair * 0.08) * bright * step(0.001, u_rim());
    col *= 1.0 - darkEdge;
    // Specular glint gliding along the warped rim with the cursor.
    let centreSide = select(smoothstep(0.0, 0.95, -n.y), top, u_edgeDir() > 0.0);
    let band = smoothstep(-5.0 * dpr, -0.5 * dpr, d) * (1.0 - smoothstep(-0.5 * dpr, 0.6 * dpr, d));
    let glint = u_hoverActive() * exp(-dxc * dxc / (1.44 * sigma() * sigma())) * band;
    let glintCol = mix(vec3f(1.0), amb, 0.55 * u_ambientMix());
    col = mix(col, glintCol, glint * u_rim() * (0.38 * centreSide + 0.10));

    // Music tint over the whole glass.
    col = mix(col, cu.amb2.rgb, ambLayer(puv, 0.92, 0.34) * u_ambientMix());
    col = mix(col, cu.amb1.rgb, ambLayer(puv, 0.52, 0.30) * u_ambientMix());
    col = mix(col, cu.amb0.rgb, ambLayer(puv, 0.10, 0.40) * u_ambientMix());

    col = mix(col, cu.body.rgb, cu.body.w);
    let alpha = 1.0 - smoothstep(-1.0 * dpr, 1.0 * dpr, d);
    let op = cu.fx.x;
    if (cu.fx.y > 0.5) {
        // « Transparent »: no fill, a 1 px white hairline (brighter on the top lip) and the droplet still bends it.
        let line = smoothstep(-1.25 * dpr, -0.25 * dpr, d) * (1.0 - smoothstep(0.0, 0.75 * dpr, d));
        let a = line * (0.18 + 0.12 * top) * op;
        return vec4f(vec3f(a), a);
    }
    // Two-layer drop shadow from the same deformed capsule (light from above), premultiplied black.
    let ds = sdShape(p + vec2f(0.0, 2.0 * dpr), hp, r);
    let dsw = sdShape(p + vec2f(0.0, 5.0 * dpr), hp, r);
    let contact = (0.13 + 0.09 * bright) * (1.0 - smoothstep(-1.0 * dpr, 5.0 * dpr, ds));
    let penumbra = 1.0 - smoothstep(-4.0 * dpr, 16.0 * dpr, dsw);
    let penA = 0.1 + 0.06 * bright;
    let shadow = contact + penA * penumbra * penumbra - contact * penA * penumbra * penumbra;
    let glow = 0.55 * u_ambientMix() * (1.0 - smoothstep(-6.0 * dpr, 20.0 * dpr, d));
    let outA = shadow + glow - shadow * glow;
    return op * vec4f(clamp(col, vec3f(0.0), vec3f(1.0)) * alpha + (1.0 - alpha) * glow * amb, alpha + (1.0 - alpha) * outA);
}
