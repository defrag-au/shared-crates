// render-core's accumulation loop (`render.rs`), a band of rows at a time.
//
// The host's shader supplies the closure the CPU loop is given:
//
//   fn host_shade(x: u32, y: u32) -> vec4<f32>   // radiance, coverage
//
// Each dispatch gives every unsettled pixel in the band its next `least`
// samples and then judges its grain, as `render_rows_sampled_into` does. The
// running sums live in `pixels` between dispatches.

struct Film {
    width: u32,
    height: u32,
    /// The first row of the band this dispatch covers.
    first_row: u32,
    seed: u32,
    least: u32,
    most: u32,
    noise: f32,
    pad: u32,
}

struct Pixel {
    /// Radiance in the first three, coverage in the fourth.
    sum: vec4<f32>,
    squares: vec4<f32>,
    /// Samples taken, with `SETTLED` set once the pixel takes no more.
    count: u32,
}

const SETTLED: u32 = 0x80000000u;
/// `Sampling::SHADOW`.
const SHADOW: f32 = 0.02;

@group(0) @binding(0) var<storage, read> nodes: array<Node>;
@group(0) @binding(1) var<storage, read> triangles: array<Triangle>;
@group(0) @binding(2) var<storage, read> positions: array<vec4<f32>>;
@group(0) @binding(3) var<uniform> film: Film;
@group(0) @binding(4) var<storage, read_write> pixels: array<Pixel>;

/// `Sampling::settled`.
fn settled(count: u32, sum: vec4<f32>, squares: vec4<f32>) -> bool {
    if count < 2u {
        return false;
    }
    let n = f32(count);
    let mean = sum / n;
    let spread = max(squares - sum * mean, vec4<f32>(0.0));
    let error = sqrt(spread / (n * (n - 1.0)));
    let floor = vec4<f32>(SHADOW, SHADOW, SHADOW, 1.0);
    return all(error <= film.noise * max(mean, floor));
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let x = id.x;
    let y = id.y + film.first_row;
    if x >= film.width || y >= film.height {
        return;
    }
    let index = y * film.width + x;
    var count = pixels[index].count;
    if (count & SETTLED) != 0u {
        return;
    }
    var sum = pixels[index].sum;
    var squares = pixels[index].squares;
    sample_pixel = hash32(index ^ film.seed);
    let end = min(count + film.least, film.most);
    while count < end {
        sample_step = count;
        let shaded = host_shade(x, y);
        sum += shaded;
        squares += shaded * shaded;
        count += 1u;
    }
    if count >= film.most || (count % film.least == 0u && settled(count, sum, squares)) {
        count |= SETTLED;
    }
    pixels[index].sum = sum;
    pixels[index].squares = squares;
    pixels[index].count = count;
}
