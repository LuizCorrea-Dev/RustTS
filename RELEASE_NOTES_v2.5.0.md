# RustTS v2.5.0-rts — WebGPU 2D Per-Pixel Compute Dispatch (`@gpu_kernel(dim = 2)`), Zero-Copy Browser WebAssembly (`--target=wasm-browser`) & Unified Web SDK (`--emit-web-sdk`)

> **Tag:** `v2.5.0` (`v2.5.0-rts`) | **Compilador:** `rtsc 2.5.0-rts` | **Testes:** `109/109 PASS` (`cargo test`)

A **RustTS `v2.5.0-rts`** traz a unificação completa de computação de alto desempenho para a Web a partir de um único arquivo `.rts`: **WebGPU Compute Shaders 2D por pixel** com coalescência de memória garantida, **WebAssembly Zero-Copy puro para navegadores** (`--target=wasm-browser`, sem dependência de WASI), e **geração automática de SDK TypeScript unificado** (`--emit-web-sdk`) com metadados explícitos de *dispatch* 1D/2D/3D e fallback transparente para Wasm.

---

## 1. WebGPU 2D Per-Pixel Compute Dispatch (`src/ast.rs`, `src/parser.rs`, `src/codegen_gpu.rs`, `src/sema.rs`, `src/codegen_mlir.rs`, `src/gbnf_exporter.rs`)

### 1.1 Metadados Explícitos no Atributo `@gpu_kernel(...)`
Para evoluir de *dispatch* 1D por linha para *dispatch* **2D por pixel** sem quebrar nenhum kernel 1D existente (como `step_radiation_field`):
- **`@gpu_kernel`** → mantém o padrão **1D** (`dim = 1`, `@workgroup_size(64, 1, 1)`).
- **`@gpu_kernel(dim = 2)`** → emite **`@compute @workgroup_size(16, 16, 1)`** (256 threads por bloco, padrão seguro para WebGPU em desktop e mobile).
- **`@gpu_kernel(workgroup = [16, 16])`** ou **`@gpu_kernel(dim = 2, workgroup = [8, 8])`** → controle explícito das dimensões de *workgroup* em WGSL (`@workgroup_size`) e SPIR-V (`OpExecutionMode ... LocalSize`).

### 1.2 Promoção de Loops Aninhados com Coalescência de Memória (`memory coalescing`)
- Em kernels `dim = 2`, o `codegen_gpu.rs` reconhece o padrão `for y in sy..ey { ... for x in sx..ex { ... } }` e elimina **ambos** os loops:
  - **Loop interno (`x`, eixo contíguo na memória) → `global_id.x`**
  - **Loop externo (`y`, linhas) → `global_id.y`**
- Emite o prólogo seguro no WGSL:
  ```wgsl
  let x: u32 = global_id.x + u32(start_x);
  let y: u32 = global_id.y + u32(start_y);
  if (x >= u32(end_x) || y >= u32(end_y)) {
      return;
  }
  ```

### 1.3 Preservação de Declarações `let` Puras entre `for y` e `for x`
- Declarações `let` puras (sem efeitos colaterais, ex.: `let row: u32 = y * w;`) colocadas entre o `for y` e o `for x` são aceitas pelo analisador de promoção 2D e emitidas imediatamente após o *bounds check* `if (x >= ... || y >= ...) { return; }`.

---

## 2. Backend Browser Zero-Copy WebAssembly (`--target=wasm-browser` / `--target=wat-browser`)

- **`src/codegen_wasi.rs` + `src/main.rs`**: gera módulos `.wasm` (binário puro) e `.wat` sem imports `wasi_snapshot_preview1`, exportando `memory`, `rts_alloc`, `rts_arena_reset`, `rts_arena_cursor` e todas as funções `pub fn` do módulo `.rts` para execução Zero-Copy em navegadores (Next.js / React / Web Workers).
- **`RtsKernelParams` em WGSL (`src/codegen_gpu.rs`)**: parâmetros escalares de kernels GPU são empacotados automaticamente em `struct RtsKernelParams` com alinhamento `std140` em `@group(0) @binding(N) var<uniform> rts_params`.

---

## 3. Sincronização Automática com o Host TypeScript (`--emit-web-sdk`, `src/codegen_ts_sdk.rs`)

- **`RTS_GPU_KERNELS`**: tabela tipada gerada a partir dos atributos `@gpu_kernel(...)` da AST com `dim: 1 | 2 | 3` e `workgroupSize: readonly [wx, wy, wz]`.
- **`RtsWebGpuRuntime.dispatchKernel(...)` e `dispatch_<kernel>(...)`**: calcula e chama `pass.dispatchWorkgroups(...)` corretamente em 1D, 2D ou 3D de acordo com o metadado do kernel (ex.: `Math.ceil(width / 16), Math.ceil(height / 16), 1` para 2D e `Math.ceil(count / 64), 1, 1` para 1D).
- **`RtsWasmZeroCopyRuntime` + `loadRtsWebRuntime()`**: detecção automática de `navigator.gpu` com fallback transparente para `.wasm` Zero-Copy e *views* dinâmicas sobre `exports.memory.buffer` (imune a *detached ArrayBuffer* após `memory.grow()`).

---

## 4. Como Instalar e Testar

```bash
git clone https://github.com/LuizCorrea-Dev/RustTS.git
cd RustTS
cargo test
# 109 passed; 0 failed

cargo install --path . --force
rtsc --version
# rtsc 2.5.0-rts

# Exemplo: gerar WGSL 2D, Wasm Browser Zero-Copy e Web SDK sincronizado
rtsc build kernel.rts --target=wgsl -o kernel.wgsl
rtsc build kernel.rts --target=wasm-browser -o kernel.wasm
rtsc build kernel.rts --emit-web-sdk -o kernel_web_sdk.ts
```
