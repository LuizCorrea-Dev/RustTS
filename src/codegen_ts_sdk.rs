use crate::ast::*;
use crate::codegen_gpu::GpuCodegen;

/// Gerador da Ponte de Contrato TypeScript (`rtsc build --emit-ts-sdk` — v2.5.0-rts).
/// 1. Preserva inteiros de 64 bits (`u64`, `i64`, `usize`) como `string` decimal na serialização JSON
///    para impedir perda de precisão acima de 2^53 - 1 (IEEE-754 Double).
/// 2. Exporta `RtsResult<T, E>` como Discriminated Union sem `throw` para funções que retornam `Result<T, E>`.
pub struct TsSdkCodegen;

impl TsSdkCodegen {
    pub fn emit_typescript_sdk(module: &Module) -> String {
        let mut ts = String::new();

        ts.push_str("// ==========================================================================\n");
        ts.push_str("// Generated deterministically by rtsc 2.5.0-rts --emit-ts-sdk\n");
        ts.push_str(&format!("// Source Backend Module: {}\n", module.path.join(".")));
        ts.push_str("// Architecture Rule: Tier-1 RustTS Backend (RequestArena) -> Typed TS SDK\n");
        ts.push_str("// Safety Guarantee: u64/i64 mapped to string (IEEE-754 53-bit overflow proof)\n");
        ts.push_str("// ==========================================================================\n\n");

        ts.push_str("export type RtsResult<T, E> =\n  | { readonly ok: true; readonly value: T }\n  | { readonly ok: false; readonly error: E };\n\n");

        // 1. Exporta todas as Structs como interfaces TypeScript imutáveis (`readonly`)
        for item in &module.items {
            if let Item::Struct(s) = item {
                ts.push_str(&format!("export interface {} {{\n", s.name));
                for f in &s.fields {
                    ts.push_str(&format!(
                        "  readonly {}: {};\n",
                        f.name,
                        Self::map_ts_type(&f.ty)
                    ));
                }
                ts.push_str("}\n\n");
            }
        }

        // 2. Exporta todas as Enums como Discriminated Unions TypeScript
        for item in &module.items {
            if let Item::Enum(e) = item {
                let variants: Vec<String> = e
                    .variants
                    .iter()
                    .map(|v| match &v.payload {
                        Some(ty) => format!(
                            "{{ readonly tag: \"{}\"; readonly value: {} }}",
                            v.name,
                            Self::map_ts_type(ty)
                        ),
                        None => format!("{{ readonly tag: \"{}\" }}", v.name),
                    })
                    .collect();
                ts.push_str(&format!(
                    "export type {} =\n  | {};\n\n",
                    e.name,
                    variants.join("\n  | ")
                ));
            }
        }

        // 3. Exporta o Cliente HTTP Tipado para cada função anotada com `@route(method, path)`
        ts.push_str("export class RustTSClient {\n");
        ts.push_str("  constructor(private readonly baseUrl: string) {}\n\n");

        for item in &module.items {
            if let Item::Function(f) = item {
                let route_attr = f.attributes.iter().find_map(|a| match a {
                    Attribute::Route { method, path } => Some((method.clone(), path.clone())),
                    _ => None,
                });

                if let Some((method, path)) = route_attr {
                    let non_cap_params: Vec<&FnParam> =
                        f.params.iter().filter(|p| !p.is_cap).collect();
                    let ts_params: Vec<String> = non_cap_params
                        .iter()
                        .map(|p| format!("{}: {}", p.name, Self::map_ts_type(&p.ty)))
                        .collect();

                    let (ret_ts, is_result_contract) = match &f.return_type {
                        Some(TypeExpr::Result(ok_ty, err_ty)) => (
                            format!(
                                "RtsResult<{}, {}>",
                                Self::map_ts_type(ok_ty),
                                Self::map_ts_type(err_ty)
                            ),
                            Some(Self::map_ts_type(ok_ty)),
                        ),
                        Some(other) => (Self::map_ts_type(other), None),
                        None => ("void".to_string(), None),
                    };

                    ts.push_str(&format!(
                        "  /**\n   * Route: {} {}\n   * Backed by RustTS O(1) RequestArena\n   */\n",
                        method, path
                    ));
                    ts.push_str(&format!(
                        "  public async {}({}): Promise<{}> {{\n",
                        f.name,
                        ts_params.join(", "),
                        ret_ts
                    ));

                    let mut interpolated_path = path.clone();
                    for p in &non_cap_params {
                        let placeholder = format!(":{}", p.name);
                        if interpolated_path.contains(&placeholder) {
                            interpolated_path = interpolated_path.replace(
                                &placeholder,
                                &format!("${{encodeURIComponent(String({}))}}", p.name),
                            );
                        }
                    }

                    ts.push_str(&format!(
                        "    const res = await fetch(`${{this.baseUrl}}{}`, {{\n      method: \"{}\",\n      headers: {{ \"Accept\": \"application/json\" }},\n    }});\n",
                        interpolated_path, method
                    ));
                    if let Some(ok_ts) = is_result_contract {
                        ts.push_str("    if (!res.ok) {\n      return { ok: false, error: (await res.json()) };\n    }\n");
                        ts.push_str(&format!(
                            "    return {{ ok: true, value: (await res.json()) as {} }};\n",
                            ok_ts
                        ));
                    } else {
                        ts.push_str(&format!("    return (await res.json()) as {};\n", ret_ts));
                    }
                    ts.push_str("  }\n");
                }
            }
        }

        ts.push_str("}\n");
        ts
    }

    /// Gera um SDK Web TypeScript pronto para Next.js / React (`rtsc build --emit-web-sdk`):
    /// - Detecta `navigator.gpu` (WebGPU) e executa o shader `.wgsl` gerado do mesmo `.rts`.
    /// - Faz fallback automatico e transparente para `.wasm` Zero-Copy (`--target=wasm-browser`).
    /// - Recria views (`Uint8ClampedArray` / `Uint32Array` / `Float32Array`) dinamicamente sobre
    ///   `memory.buffer` a cada acesso para evitar bugs de *detached ArrayBuffer* apos `memory.grow()`.
    pub fn emit_web_sdk(module: &Module, module_stem: &str) -> String {
        let mut ts = String::new();
        let mod_name = if module.path.is_empty() {
            module_stem.to_string()
        } else {
            module.path.join(".")
        };

        ts.push_str("// ==========================================================================\n");
        ts.push_str("// Generated deterministically by rtsc 2.5.0-rts --emit-web-sdk\n");
        ts.push_str(&format!("// Source Module: {}\n", mod_name));
        ts.push_str("// Runtime: WebGPU (.wgsl) with automatic Zero-Copy WebAssembly (.wasm) fallback\n");
        ts.push_str("// Safety: Dynamic views over memory.buffer (detached ArrayBuffer proof after memory.grow)\n");
        ts.push_str("// ==========================================================================\n\n");

        let mut wasm_exports = Vec::new();
        let mut gpu_kernels: Vec<(String, u8, [u32; 3])> = Vec::new();
        for item in &module.items {
            if let Item::Function(f) = item {
                if GpuCodegen::is_gpu_entry_fn(f) {
                    let (dim, wg) = GpuCodegen::gpu_kernel_config(f);
                    gpu_kernels.push((f.name.clone(), dim, wg));
                }
                if !f.is_pub {
                    continue;
                }
                let mut param_sigs = Vec::new();
                for p in &f.params {
                    if let Some(cap) = &p.capability {
                        if matches!(
                            cap.kind,
                            CapabilityKind::ReadSlice
                                | CapabilityKind::MutSlice
                                | CapabilityKind::ReadColumn
                                | CapabilityKind::MutColumn
                        ) {
                            param_sigs.push(format!("{}_ptr: number", p.name));
                        }
                    } else if !p.is_cap {
                        param_sigs.push(format!("{}: number", p.name));
                    }
                }
                let ret_ts = if f.return_type.is_some() { "number" } else { "void" };
                wasm_exports.push(format!("  {}({}): {};", f.name, param_sigs.join(", "), ret_ts));
            }
        }

        ts.push_str("export interface RtsWasmExports {\n");
        ts.push_str("  memory: WebAssembly.Memory;\n");
        ts.push_str("  rts_alloc(bytes: number): number;\n");
        ts.push_str("  rts_arena_reset(): void;\n");
        ts.push_str("  rts_arena_cursor(): number;\n");
        for sig in &wasm_exports {
            ts.push_str(sig);
            ts.push('\n');
        }
        ts.push_str("}\n\n");

        ts.push_str("export interface RtsGpuKernelMetadata {\n");
        ts.push_str("  readonly name: string;\n");
        ts.push_str("  readonly dim: 1 | 2 | 3;\n");
        ts.push_str("  readonly workgroupSize: readonly [number, number, number];\n");
        ts.push_str("}\n\n");

        ts.push_str("export const RTS_GPU_KERNELS = {\n");
        for (kname, dim, wg) in &gpu_kernels {
            ts.push_str(&format!(
                "  {}: {{ name: '{}', dim: {}, workgroupSize: [{}, {}, {}] as const }},\n",
                kname, kname, dim, wg[0], wg[1], wg[2]
            ));
        }
        ts.push_str("} as const;\n\n");
        ts.push_str("export type RtsGpuKernelName = keyof typeof RTS_GPU_KERNELS;\n\n");

        let mut dispatch_methods = String::new();
        for (kname, dim, wg) in &gpu_kernels {
            match dim {
                2 => {
                    dispatch_methods.push_str(&format!(
                        r#"
  /** Dispatch 2D sincronizado com `@gpu_kernel(dim = 2, workgroup = [{wx}, {wy}])` */
  dispatch_{name}(pass: GPUComputePassEncoder, width: number, height: number): void {{
    if (width <= 0 || height <= 0) return;
    pass.dispatchWorkgroups(
      Math.ceil(width / {wx}),
      Math.ceil(height / {wy}),
      1
    );
  }}
"#,
                        name = kname,
                        wx = wg[0],
                        wy = wg[1]
                    ));
                }
                3 => {
                    dispatch_methods.push_str(&format!(
                        r#"
  /** Dispatch 3D sincronizado com `@gpu_kernel(dim = 3, workgroup = [{wx}, {wy}, {wz}])` */
  dispatch_{name}(pass: GPUComputePassEncoder, width: number, height: number, depth: number): void {{
    if (width <= 0 || height <= 0 || depth <= 0) return;
    pass.dispatchWorkgroups(
      Math.ceil(width / {wx}),
      Math.ceil(height / {wy}),
      Math.ceil(depth / {wz})
    );
  }}
"#,
                        name = kname,
                        wx = wg[0],
                        wy = wg[1],
                        wz = wg[2]
                    ));
                }
                _ => {
                    dispatch_methods.push_str(&format!(
                        r#"
  /** Dispatch 1D sincronizado com `@gpu_kernel(dim = 1, workgroup = [{wx}])` */
  dispatch_{name}(pass: GPUComputePassEncoder, count: number): void {{
    if (count <= 0) return;
    pass.dispatchWorkgroups(Math.ceil(count / {wx}), 1, 1);
  }}
"#,
                        name = kname,
                        wx = wg[0]
                    ));
                }
            }
        }

        ts.push_str(&format!(
            r#"export type RtsBackendKind = 'webgpu' | 'wasm-zero-copy';

export interface RtsWebRuntimeOptions {{
  wasmUrl?: string;
  wgslUrl?: string;
  preferWebGPU?: boolean;
}}

/**
 * Runtime Zero-Copy para WebAssembly gerado por `rtsc --target=wasm-browser`.
 * Todas as views sao recriadas dinamicamente a partir de `exports.memory.buffer`,
 * garantindo seguranca total apos `memory.grow()`.
 */
export class RtsWasmZeroCopyRuntime {{
  constructor(public readonly exports: RtsWasmExports) {{}}

  static async load(wasmUrl = '/rts/{stem}.wasm'): Promise<RtsWasmZeroCopyRuntime> {{
    const res = await fetch(wasmUrl);
    if (!res.ok) {{
      throw new Error(`Falha ao carregar modulo Wasm (${{res.status}}): ${{wasmUrl}}`);
    }}
    let instance: WebAssembly.Instance;
    if (typeof WebAssembly.instantiateStreaming === 'function') {{
      try {{
        const streamed = await WebAssembly.instantiateStreaming(res.clone(), {{}});
        instance = streamed.instance;
      }} catch {{
        const bytes = await res.arrayBuffer();
        const result = await WebAssembly.instantiate(bytes, {{}});
        instance = result.instance;
      }}
    }} else {{
      const bytes = await res.arrayBuffer();
      const result = await WebAssembly.instantiate(bytes, {{}});
      instance = result.instance;
    }}
    return new RtsWasmZeroCopyRuntime(instance.exports as unknown as RtsWasmExports);
  }}

  alloc(bytes: number): number {{
    return this.exports.rts_alloc(bytes);
  }}

  resetArena(): void {{
    this.exports.rts_arena_reset();
  }}

  /** View dinamica sobre memory.buffer (nunca retem referencia a ArrayBuffer antigo) */
  viewU8(ptr: number, byteLen: number): Uint8Array<ArrayBuffer> {{
    return new Uint8Array(this.exports.memory.buffer as ArrayBuffer, ptr, byteLen);
  }}

  viewClampedU8(ptr: number, byteLen: number): Uint8ClampedArray<ArrayBuffer> {{
    return new Uint8ClampedArray(this.exports.memory.buffer as ArrayBuffer, ptr, byteLen);
  }}

  viewU32(ptr: number, count: number): Uint32Array<ArrayBuffer> {{
    return new Uint32Array(this.exports.memory.buffer as ArrayBuffer, ptr, count);
  }}

  viewF32(ptr: number, count: number): Float32Array<ArrayBuffer> {{
    return new Float32Array(this.exports.memory.buffer as ArrayBuffer, ptr, count);
  }}
}}

/**
 * Runtime WebGPU gerado a partir do mesmo arquivo `.rts` (`rtsc --target=wgsl`).
 */
export class RtsWebGpuRuntime {{
  private constructor(
    public readonly device: GPUDevice,
    public readonly shaderModule: GPUShaderModule,
    public readonly wgslCode: string
  ) {{}}

  static async tryCreate(wgslUrl = '/rts/{stem}.wgsl'): Promise<RtsWebGpuRuntime | null> {{
    if (typeof navigator === 'undefined' || !('gpu' in navigator)) {{
      return null;
    }}
    try {{
      const gpu = (navigator as unknown as {{ gpu: GPU }}).gpu;
      const adapter = await gpu.requestAdapter();
      if (!adapter) return null;
      const device = await adapter.requestDevice();
      const res = await fetch(wgslUrl);
      if (!res.ok) return null;
      const wgslCode = await res.text();
      const shaderModule = device.createShaderModule({{ code: wgslCode }});
      return new RtsWebGpuRuntime(device, shaderModule, wgslCode);
    }} catch {{
      return null;
    }}
  }}

  /**
   * Despacha um compute kernel lendo o metadado 1D/2D/3D emitido pelo compilador (`RTS_GPU_KERNELS`).
   */
  dispatchKernel(
    pass: GPUComputePassEncoder,
    kernelName: RtsGpuKernelName,
    sizeX: number,
    sizeY = 1,
    sizeZ = 1
  ): void {{
    const meta: RtsGpuKernelMetadata = RTS_GPU_KERNELS[kernelName];
    const [wx, wy, wz] = meta.workgroupSize;
    if (meta.dim === 2) {{
      if (sizeX <= 0 || sizeY <= 0) return;
      pass.dispatchWorkgroups(Math.ceil(sizeX / wx), Math.ceil(sizeY / wy), 1);
    }} else if (meta.dim === 3) {{
      if (sizeX <= 0 || sizeY <= 0 || sizeZ <= 0) return;
      pass.dispatchWorkgroups(Math.ceil(sizeX / wx), Math.ceil(sizeY / wy), Math.ceil(sizeZ / wz));
    }} else {{
      if (sizeX <= 0) return;
      pass.dispatchWorkgroups(Math.ceil(sizeX / wx), 1, 1);
    }}
  }}
{dispatch_methods}}}

/**
 * Carregador unificado (WebGPU com fallback automatico para Wasm Zero-Copy).
 */
export async function loadRtsWebRuntime(options: RtsWebRuntimeOptions = {{}}): Promise<{{
  activeBackend: RtsBackendKind;
  wasm: RtsWasmZeroCopyRuntime;
  webgpu: RtsWebGpuRuntime | null;
}}> {{
  const wasmUrl = options.wasmUrl ?? '/rts/{stem}.wasm';
  const wgslUrl = options.wgslUrl ?? '/rts/{stem}.wgsl';
  const preferWebGPU = options.preferWebGPU ?? true;

  const [wasm, webgpu] = await Promise.all([
    RtsWasmZeroCopyRuntime.load(wasmUrl),
    preferWebGPU ? RtsWebGpuRuntime.tryCreate(wgslUrl) : Promise.resolve(null),
  ]);

  return {{
    activeBackend: webgpu ? 'webgpu' : 'wasm-zero-copy',
    wasm,
    webgpu,
  }};
}}
"#,
            stem = module_stem,
            dispatch_methods = dispatch_methods
        ));

        ts
    }

    fn map_ts_type(ty: &TypeExpr) -> String {
        match ty {
            TypeExpr::Primitive(p) => match p {
                PrimitiveType::I8
                | PrimitiveType::I16
                | PrimitiveType::I32
                | PrimitiveType::U8
                | PrimitiveType::U16
                | PrimitiveType::U32
                | PrimitiveType::F32
                | PrimitiveType::F64
                | PrimitiveType::Fix32 => "number".to_string(),
                // Inteiros de 64 bits mapeados como string decimal para evitar perda de precisão (> 2^53 - 1) no JSON.parse
                PrimitiveType::I64 | PrimitiveType::U64 | PrimitiveType::Usize => {
                    "string".to_string()
                }
                PrimitiveType::Bool => "boolean".to_string(),
                PrimitiveType::Str
                | PrimitiveType::StrView
                | PrimitiveType::String
                | PrimitiveType::Str64
                | PrimitiveType::Str128
                | PrimitiveType::Str256 => "string".to_string(),
            },
            TypeExpr::Option(inner) => format!("{} | null", Self::map_ts_type(inner)),
            TypeExpr::Named { name, generics } if name == "Json" && generics.len() == 1 => {
                Self::map_ts_type(&generics[0])
            }
            TypeExpr::Named { name, .. } => name.clone(),
            _ => "unknown".to_string(),
        }
    }
}
