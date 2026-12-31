use anyhow::Result;
use fastembed::{Bgem3Embedding, Bgem3InitOptions, Bgem3Model};

use crate::paths;

pub struct Embedder {
    model: Bgem3Embedding,
}

impl Embedder {
    pub fn new() -> Result<Self> {
        let cache = paths::project_dirs()?.cache_dir().to_path_buf();
        std::fs::create_dir_all(&cache).ok();
        let model = Bgem3Embedding::try_new(
            Bgem3InitOptions::new(Bgem3Model::BGEM3Q)
                .with_cache_dir(cache)
                .with_show_download_progress(true),
        )?;
        Ok(Self { model })
    }

    pub fn embed_one(&mut self, text: &str) -> Result<Vec<f32>> {
        let out = self.model.embed(vec![text], None)?;
        let mut v = out
            .dense
            .into_iter()
            .next()
            .unwrap_or_else(|| vec![0.0; 1024]);
        normalize(&mut v);
        Ok(v)
    }
}

fn normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}
