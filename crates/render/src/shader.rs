use naga::valid::{Capabilities, ValidationFlags, Validator};

/// Parsed and validated WGSL. Backends translate it to their own format.
pub struct Shader {
    pub module: naga::Module,
    pub info: naga::valid::ModuleInfo,
    /// Content hash of the source (a key for caching compiled modules).
    pub hash: u64,
    pub push_constant_size: u32,
    /// Group 1 bindings: (binding, kind).
    pub buffers: Vec<(u32, BufferKind)>,
    /// The original source body, without the renderer prelude. Kept so a backend
    /// can build the descriptor-indexing-free atlas variant on demand.
    source: String,
    name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufferKind {
    Uniform,
    StorageRead,
    StorageWrite,
}

#[derive(Debug)]
pub struct ShaderError(pub String);

impl std::fmt::Display for ShaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Shader {
    /// `name` only shows up in error messages.
    pub fn from_wgsl(name: &str, source: &str) -> Result<Shader, ShaderError> {
        Self::parse(name, source, crate::PRELUDE, source)
    }

    /// Builds a shader variant which replaces `textures[index]` sampling with
    /// format-pool atlas sampling. This variant needs only ordinary storage
    /// buffers and 2D-array textures, not descriptor indexing or bindless
    /// texture arrays. Backends should use it only when their texture backend
    /// supplies the atlas bindings described by `atlas_shader::PRELUDE`.
    pub fn atlas_variant(&self) -> Result<Shader, ShaderError> {
        let rewritten = crate::atlas_shader::rewrite_texture_samples(&self.source);
        Self::parse(&self.name, &rewritten, crate::atlas_shader::PRELUDE, &self.source)
    }

    /// Original WGSL body without the renderer prelude, for backend-specific shader variants.
    pub fn source(&self) -> &str {
        &self.source
    }

    fn parse(name: &str, source: &str, prelude: &str, original_source: &str) -> Result<Shader, ShaderError> {
        let full = format!("{}\n{}", prelude, source);
        let prelude_lines = prelude.lines().count() + 1;
        let module = naga::front::wgsl::parse_str(&full).map_err(|e| {
            let msg = e.emit_to_string(&full);
            ShaderError(format!("{name}: {} (line numbers include {prelude_lines} prelude lines)", msg))
        })?;
        let info = Validator::new(ValidationFlags::all(), Capabilities::all())
            .validate(&module)
            .map_err(|e| ShaderError(format!("{name}: {}", e.emit_to_string(&full))))?;

        let mut push_constant_size = 0;
        let mut buffers = Vec::new();
        for (_, var) in module.global_variables.iter() {
            match var.space {
                naga::AddressSpace::Immediate => {
                    push_constant_size = module.types[var.ty].inner.size(module.to_ctx());
                }
                naga::AddressSpace::Uniform | naga::AddressSpace::Storage { .. } => {
                    let Some(b) = &var.binding else { continue };
                    if b.group != 1 {
                        continue;
                    }
                    let kind = match var.space {
                        naga::AddressSpace::Uniform => BufferKind::Uniform,
                        naga::AddressSpace::Storage { access } if access.contains(naga::StorageAccess::STORE) => BufferKind::StorageWrite,
                        _ => BufferKind::StorageRead,
                    };
                    buffers.push((b.binding, kind));
                }
                _ => {}
            }
        }
        buffers.sort_by_key(|b| b.0);

        Ok(Shader {
            module,
            info,
            hash: weft_noise::fnv(full.as_bytes()),
            push_constant_size,
            buffers,
            source: original_source.to_owned(),
            name: name.to_owned(),
        })
    }
}
