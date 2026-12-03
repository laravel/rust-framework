use tracing_subscriber::{Layer, Registry};

/// Layers registered by the application.
#[derive(Default)]
pub struct LogLayers {
    pub(crate) layers: Vec<Box<dyn Layer<Registry> + Send + Sync>>,
}

impl LogLayers {
    /// Register a tracing layer.
    pub fn layer<L>(&mut self, layer: L) -> &mut Self
    where
        L: Layer<Registry> + Send + Sync + 'static,
    {
        self.layers.push(Box::new(layer));
        self
    }
}

impl std::fmt::Debug for LogLayers {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LogLayers")
            .field("layers", &self.layers.len())
            .finish_non_exhaustive()
    }
}
