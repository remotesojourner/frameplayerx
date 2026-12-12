// The aurora round a flat screen (src/sky.rs), drawn into a panorama the
// eye passes sample (`sky_at` in scene.wgsl): across it, the turn about the
// viewer from straight behind, left to right; down it, from straight up to
// straight down. Its sums run once for each texel of a small picture, not
// for every pixel of both eyes.

struct Sky {
    // x seconds, for its slow drift
    time: vec4<f32>,
};

var<immediate> sky: Sky;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VsOut {
    // One triangle covering the picture.
    let xy = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    var o: VsOut;
    o.pos = vec4<f32>(xy, 0.0, 1.0);
    o.uv = xy * 0.5 + 0.5;
    return o;
}

const PI: f32 = 3.14159265358979;

fn hash(p: vec2<i32>) -> f32 {
    var h = (bitcast<u32>(p.x) * 1597334673u) ^ (bitcast<u32>(p.y) * 3812015801u);
    h = (h ^ (h >> 16u)) * 2246822519u;
    h = h ^ (h >> 13u);
    return f32(h) / 4294967295.0;
}

// Smooth value noise, 0 to 1.
fn noise(p: vec2<f32>) -> f32 {
    let i = vec2<i32>(floor(p));
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = mix(hash(i), hash(i + vec2<i32>(1, 0)), u.x);
    let b = mix(hash(i + vec2<i32>(0, 1)), hash(i + vec2<i32>(1, 1)), u.x);
    return mix(a, b, u.y);
}

// Noise that comes back round to where it started after a whole turn
// `turn` (radians) of `cycles` repeats: no seam behind the viewer, however
// far it has drifted.
fn round_noise(turn: f32, cycles: f32, row: f32) -> f32 {
    let x = fract(turn / (2.0 * PI) + 0.5) * cycles;
    let a = noise(vec2<f32>(x, row));
    let b = noise(vec2<f32>(x - cycles, row));
    return mix(a, b, smoothstep(cycles - 1.0, cycles, x));
}

@fragment
fn fs_sky(in: VsOut) -> @location(0) vec4<f32> {
    let t = sky.time.x;
    // Round the viewer, right positive, and up from the horizon.
    let turn = (in.uv.x - 0.5) * 2.0 * PI;
    let up = (0.5 - in.uv.y) * PI;

    // The aurora: a wall of upright curtains all round the far horizon,
    // brightest there, rising above it and going on down below it, past
    // the floor's edge, brighter in broad swells that drift along it,
    // reaching higher in some places than others, its colour turning from
    // blue to teal to green round the sky.
    let drift = t * 0.004;
    let swell = round_noise(turn + drift * 6.0, 9.0, 0.3);
    let strength = 0.3 + 1.2 * swell * swell;
    let hue = round_noise(turn + drift * 2.0, 5.0, 11.0);
    let blue = vec3<f32>(0.05, 0.35, 1.0);
    let teal = vec3<f32>(0.05, 0.75, 0.85);
    let green = vec3<f32>(0.08, 1.0, 0.45);
    let tint = mix(mix(blue, teal, smoothstep(0.15, 0.5, hue)), green, smoothstep(0.5, 0.85, hue));
    let height = radians(10.0) + radians(22.0) * round_noise(turn - drift * 4.0, 13.0, 7.3);
    let rays = 0.3 + 0.7 * round_noise(turn + drift, 240.0, 2.0 + t * 0.03)
        * round_noise(turn, 110.0, 5.0);
    // Fading away from the horizon, the rays reaching further than the
    // glow between them; downwards a little sooner.
    let away = select(abs(up) * 1.4, up, up >= 0.0);
    let rise = away / (height * (0.55 + 0.9 * rays));
    let glow = exp(-rise * 2.4) * strength * rays;
    // Night, near black.
    let night = vec3<f32>(0.0012, 0.0016, 0.0035);
    return vec4<f32>(night + tint * glow * 0.55, 1.0);
}
