// render-core's accumulation loop (`render.rs`).
//
// The host's shader supplies the closure the CPU loop is given:
//
//   fn host_shade(x: u32, y: u32) -> vec4<f32>   // radiance, coverage
//
// A pass gives each pixel it visits its next `least` samples and then judges
// its grain, as `render_rows_sampled_into` does. The running sums live in
// `pixels` between passes.
//
// The first pass (`main`) visits every pixel, a band of rows per dispatch.
// A pixel that is not settled after a pass writes its index into `waiting`,
// and each later pass (`resume`) visits only the pixels the pass before it
// left there. Late passes are then as dense as the first: without the list,
// the few pixels still sampling sit scattered among idle ones and the GPU
// spends a whole pass's time on a tenth of a pass's work.
//
// The order pixels land in `waiting` is not fixed, but nothing depends on
// it: a pixel's samples are a function of its index and step alone.

struct Film {
    width: u32,
    height: u32,
    /// `main`: the first row of the band. `resume`: the first item of
    /// `waiting`'s list that this dispatch visits.
    first: u32,
    /// `resume`: one past the last item this dispatch visits.
    last: u32,
    seed: u32,
    least: u32,
    most: u32,
    noise: f32,
    /// Where in `waiting` the list `resume` reads starts.
    read_at: u32,
    /// Where in `waiting` the list this pass writes starts.
    write_at: u32,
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

@group(0) @binding(3) var<uniform> film: Film;
@group(0) @binding(4) var<storage, read_write> pixels: array<Pixel>;
/// Element 0 counts the pixels this pass has left waiting; two lists of
/// pixel indices follow, one read and one written, at `read_at` and
/// `write_at`.
@group(0) @binding(5) var<storage, read_write> waiting: array<atomic<u32>>;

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

/// Give pixel `index` its next `least` samples, and leave it waiting if it
/// wants more.
fn expose(index: u32) {
    var count = pixels[index].count;
    if (count & SETTLED) != 0u {
        return;
    }
    let x = index % film.width;
    let y = index / film.width;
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
    } else {
        let slot = atomicAdd(&waiting[0], 1u);
        atomicStore(&waiting[film.write_at + slot], index);
    }
    pixels[index].sum = sum;
    pixels[index].squares = squares;
    pixels[index].count = count;
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let y = id.y + film.first;
    if id.x >= film.width || y >= film.height {
        return;
    }
    expose(y * film.width + id.x);
}

@compute @workgroup_size(64)
fn resume(@builtin(global_invocation_id) id: vec3<u32>) {
    let item = film.first + id.x;
    if item >= film.last {
        return;
    }
    expose(atomicLoad(&waiting[film.read_at + item]));
}
