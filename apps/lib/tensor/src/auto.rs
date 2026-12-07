//! The best backend there is: the GPU when there is one (with the `gpu`
//! feature), else the processor.
//!
//! [`Auto`] is a backend itself, so a model built on it does not need to
//! know which one it got. It hands each graph to the backend it chose.
//! `TENSOR_BACKEND=cpu` makes it choose the processor.

use crate::cpu::{Cpu, CpuCache, CpuWeight};
#[cfg(feature = "gpu")]
use crate::gpu::{Gpu, GpuCache, GpuWeight};
use crate::{Backend, CacheInfo, DType, Graph, Shape, WeightInfo};

/// The backend [`Auto::best`] chose.
pub enum Auto {
    Cpu(Cpu),
    #[cfg(feature = "gpu")]
    Gpu(Gpu),
}

/// A weight of the backend [`Auto`] chose.
pub enum AutoWeight {
    Cpu(CpuWeight),
    #[cfg(feature = "gpu")]
    Gpu(GpuWeight),
}

/// A cache of the backend [`Auto`] chose.
pub enum AutoCache {
    Cpu(CpuCache),
    #[cfg(feature = "gpu")]
    Gpu(GpuCache),
}

impl Auto {
    /// The best backend there is, with the processor's at its defaults.
    pub fn best() -> Self {
        Self::best_or(Cpu::new)
    }

    /// The best backend there is, or `cpu()` if that is the processor
    /// (made only then, as it starts its threads).
    pub fn best_or(cpu: impl FnOnce() -> Cpu) -> Self {
        let cpu_only = std::env::var("TENSOR_BACKEND").is_ok_and(|b| b.eq_ignore_ascii_case("cpu"));
        #[cfg(feature = "gpu")]
        if !cpu_only {
            match Gpu::new() {
                Ok(gpu) => return Auto::Gpu(gpu),
                Err(why) => eprintln!("tensor: no GPU ({why}); on the processor"),
            }
        }
        let _ = cpu_only;
        Auto::Cpu(cpu())
    }

    /// Which backend it is, for logs: the processor's SIMD level and
    /// threads, or the GPU's name.
    pub fn name(&self) -> String {
        match self {
            Auto::Cpu(cpu) => format!("CPU ({:?}, {} threads)", cpu.level(), cpu.threads()),
            #[cfg(feature = "gpu")]
            Auto::Gpu(gpu) => format!("GPU: {}", gpu.name()),
        }
    }

    /// The chosen backend's profile, when `TENSOR_PROFILE` is set.
    pub fn profile(&self) -> Option<String> {
        match self {
            Auto::Cpu(cpu) => cpu.profile(),
            #[cfg(feature = "gpu")]
            Auto::Gpu(gpu) => gpu.profile(),
        }
    }
}

/// A weight or cache of another backend than the one that made it: they
/// come from the same [`Auto`], so this cannot happen.
#[cfg(feature = "gpu")]
fn mixed() -> ! {
    unreachable!("a weight or cache of another backend")
}

impl WeightInfo for AutoWeight {
    fn dtype(&self) -> DType {
        match self {
            AutoWeight::Cpu(w) => w.dtype(),
            #[cfg(feature = "gpu")]
            AutoWeight::Gpu(w) => w.dtype(),
        }
    }

    fn dims(&self) -> (usize, usize) {
        match self {
            AutoWeight::Cpu(w) => w.dims(),
            #[cfg(feature = "gpu")]
            AutoWeight::Gpu(w) => w.dims(),
        }
    }
}

impl CacheInfo for AutoCache {
    fn shape(&self) -> Shape {
        match self {
            AutoCache::Cpu(c) => c.shape(),
            #[cfg(feature = "gpu")]
            AutoCache::Gpu(c) => c.shape(),
        }
    }
}

impl Backend for Auto {
    type Weight = AutoWeight;
    type Cache = AutoCache;

    fn upload(&self, dtype: DType, rows: usize, cols: usize, bytes: &[u8]) -> AutoWeight {
        match self {
            Auto::Cpu(cpu) => AutoWeight::Cpu(cpu.upload(dtype, rows, cols, bytes)),
            #[cfg(feature = "gpu")]
            Auto::Gpu(gpu) => AutoWeight::Gpu(gpu.upload(dtype, rows, cols, bytes)),
        }
    }

    fn cache(&self, shape: Shape) -> AutoCache {
        match self {
            Auto::Cpu(cpu) => AutoCache::Cpu(cpu.cache(shape)),
            #[cfg(feature = "gpu")]
            Auto::Gpu(gpu) => AutoCache::Gpu(gpu.cache(shape)),
        }
    }

    fn copy_cache(&self, from: &AutoCache, to: &AutoCache, rows: usize) {
        match (self, from, to) {
            (Auto::Cpu(cpu), AutoCache::Cpu(from), AutoCache::Cpu(to)) => {
                cpu.copy_cache(from, to, rows)
            }
            #[cfg(feature = "gpu")]
            (Auto::Gpu(gpu), AutoCache::Gpu(from), AutoCache::Gpu(to)) => {
                gpu.copy_cache(from, to, rows)
            }
            #[cfg(feature = "gpu")]
            _ => mixed(),
        }
    }

    fn run(&self, graph: &Graph<'_, Self>, inputs: &[&[f32]]) -> Vec<Vec<f32>> {
        match self {
            Auto::Cpu(cpu) => {
                let graph = graph.map::<Cpu>(
                    |w| match w {
                        AutoWeight::Cpu(w) => w,
                        #[cfg(feature = "gpu")]
                        _ => mixed(),
                    },
                    |c| match c {
                        AutoCache::Cpu(c) => c,
                        #[cfg(feature = "gpu")]
                        _ => mixed(),
                    },
                );
                cpu.run(&graph, inputs)
            }
            #[cfg(feature = "gpu")]
            Auto::Gpu(gpu) => {
                let graph = graph.map::<Gpu>(
                    |w| match w {
                        AutoWeight::Gpu(w) => w,
                        _ => mixed(),
                    },
                    |c| match c {
                        AutoCache::Gpu(c) => c,
                        _ => mixed(),
                    },
                );
                gpu.run(&graph, inputs)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A graph through [`Auto`] gives what the processor's backend gives.
    #[test]
    fn runs_graphs_on_the_backend_it_chose() {
        let auto = Auto::best();
        let cpu = Cpu::new();
        let (rows, cols) = (5, 64);
        let w: Vec<f32> = (0..rows * cols).map(|i| (i % 7) as f32 - 3.0).collect();
        let bytes: Vec<u8> = w.iter().flat_map(|v| v.to_le_bytes()).collect();
        let x: Vec<f32> = (0..2 * cols).map(|i| (i % 5) as f32 * 0.25).collect();
        let (wa, wc) = (
            auto.upload(DType::F32, rows, cols, &bytes),
            cpu.upload(DType::F32, rows, cols, &bytes),
        );
        let (ca, cc) = (
            auto.cache(Shape([1, 4, rows])),
            cpu.cache(Shape([1, 4, rows])),
        );

        fn build<'a, B: Backend>(w: &'a B::Weight, cache: &'a B::Cache, cols: usize) -> Graph<'a, B>
        where
            B::Weight: WeightInfo,
            B::Cache: CacheInfo,
        {
            let mut graph = Graph::new();
            let x = graph.input(Shape([1, 2, cols]));
            let y = graph.matmul(x, w);
            let y = graph.silu(y);
            let y = graph.write_cache(cache, y, 1);
            graph.output(y);
            let read = graph.read_cache(cache, 3);
            graph.output(read);
            graph
        }
        let got = auto.run(&build(&wa, &ca, cols), &[&x]);
        let expected = cpu.run(&build(&wc, &cc, cols), &[&x]);
        for (g, e) in got.iter().zip(&expected) {
            assert_eq!(g.len(), e.len());
            for (g, e) in g.iter().zip(e) {
                assert!((g - e).abs() <= 1e-4 * (1.0 + e.abs()), "{g} vs {e}");
            }
        }
    }
}
