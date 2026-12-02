# RustTS v2.3.1-rts — RHI GPU Programável (GfxDevice, RenderGraph, ShadowAtlas, Compute Zero-Readback) & Paridade --llvm / HAL

> **Tag:** `v2.3.1` (`v2.3.1-rts`) | **Compilador & Engine:** `rtsc 2.3.1-rts` | **Testes:** `88/88 PASS` (`cargo test`)

A **RustTS `v2.3.1-rts`** introduz a arquitetura completa de **RHI GPU Programável** em 4 camadas (`GfxDevice`, Compute/Storage Zero-Readback, `RenderGraph` + `TargetPool` e `ShadowAtlas` Transacional) nos backends C99 e `--llvm`, corrige bugs críticos de geração de código e verificação estática no pipeline LLVM IR / Sema (incluindo *alloca hoisting* contra stack overflow e curto-circuito `&&`/`||`), amplia a `StaticArena` até 1024 MB (`--arena-mb`) e `str.len()`/`byte_at()`, expande o HAL (Raw Mouse `WM_INPUT`, gatilhos de gamepad e streaming WAV) e adiciona novos módulos zero-heap da engine (`coroutine`, `bvh`, `navmesh_3d`, `toml_loader` e novos widgets em `imgui_rts`).

---

## Principais Novidades da `v2.3.1-rts`

### 1. Camada 1 — `GfxDevice` RHI Programável (`src/engine/gpu/rhi.rts` & `vulkan_defs.rts`)
- **Correção do Pipeline PBR Vulkan & Custom SPIR-V:** `dev->vk_pipe_pbr_3d` agora é inicializado e vinculado corretamente em `rtsc_vk_end_and_present`, com *descriptor sets* multi-textura para os 4 slots PBR (`Albedo`, `Normal`, `AO`, `Metalness`), validação segura de `lights_ubo_off`/`bones_ubo_off` e suporte ao binding `fn_bdesc` em pipelines SPIR-V customizados.
- **Pool de Texturas Expandido, Clear, Shadow Pass, Pós-Processamento, MSAA e HUD 2D:**
  - Pool e *descriptor pool* Vulkan expandidos de 64 para **256 texturas** com `rhi_texture_destroy`, `maxAnisotropy` e *mip levels*.
  - Controle explícito de clear color (`rhi_set_clear_color`), passes dedicados de sombra (`rhi_begin_shadow_pass`, `rhi_end_shadow_pass`), pós-processamento (`rhi_set_postprocess_params`), amostragem MSAA (`rhi_set_msaa_samples`) e fila HUD 2D nativa (`rhi_draw_rect_2d`, `rhi_draw_text_2d` com fonte bitmap 8×8).
- **Alinhamento e Profundidade Unificados:** `CLIP_DEPTH_ZERO_TO_ONE = 1` (`[0, 1]`), `GFX_UNIFORM_OFFSET_ALIGNMENT = 256` (`rhi_align_uniform_offset`) e `GFX_STORAGE_OFFSET_ALIGNMENT = 4`.
- **Cache Imutável de Pipelines (`PipelineDesc`):** `rhi_pipeline_desc_default` e `rhi_get_or_create_pipeline` com hash FNV-1a 64-bit separando estado imutável de estado dinâmico (`rhi_set_viewport`, `rhi_set_scissor`, `rhi_set_stencil_reference`).
- **Render Passes Explícitos e G-Buffer MRT (`RenderPassDesc`):** `rhi_create_render_target` com suporte a múltiplos *color attachments* (`rhi_framebuffer_color_texture`, `rhi_framebuffer_depth_texture`, `rhi_framebuffer_gbuffer_texture`), `rhi_begin_render_pass` / `rhi_end_render_pass` sem *sticky state* e *clear* configurável.
- **Readback Assíncrono, `PassTimer` e *Device Loss Recovery*:**
  - `rhi_request_buffer_readback`, `rhi_request_texture_readback`, `rhi_poll_readback`, `rhi_take_readback_u8` e `rhi_take_readback_f32`.
  - Instrumentação de passes GPU via `rhi_timer_begin_pass`, `rhi_timer_end_pass` e `rhi_timer_last_pass_ms`.
  - Máquina de estados de recuperação de contexto (`DEVICE_STATE_LIVE`, `DEVICE_STATE_LOST`, `DEVICE_STATE_RECOVERING`, `DEVICE_STATE_DEAD`, `rhi_begin_device_frame`, `rhi_recover_device`, `rhi_device_generation`).

### 2. Camada 2 — GPU Compute & Storage Buffers Zero-Readback (`src/codegen_gpu.rs` & `src/sema.rs`)
- **Slices em `@gpu_kernel` e Structs `@shader_shared` Aninhadas:** `cap ReadSlice<T>` e `cap MutSlice<T>` agora são aceitos em `@gpu_kernel` e traduzidos diretamente para `@group(0) @binding(N) var<storage, read / read_write>` em WebGPU WGSL; structs `@shader_shared` podem conter outras structs `@shader_shared` mantendo validação de layout `std140`/`std430`.
- **Simulação GPU Zero-Readback:** buffers criados com `BUFFER_USAGE_STORAGE | BUFFER_USAGE_VERTEX` (`rhi_create_buffer`, `rhi_update_buffer_f32`) são processados por `rhi_dispatch_compute` / `rhi_dispatch_compute_indirect` e vinculados diretamente como Vertex Buffer (`rhi_bind_vertex_buffer`) ou Indirect Buffer (`rhi_draw_indexed_indirect`) sem cópia de volta para a CPU.

### 3. Camada 3 — `RenderGraph` Declarativo + `TargetPool` (`src/engine/gpu/render_graph.rts`)
- Novo módulo `engine.gpu.render_graph` com declaração de alvos transientes e externos (`TargetDesc`, `rg_target_desc_scaled`, `rg_target_desc_fixed`, `rg_create_target`, `rg_create_external_target`, `rg_import_texture`, `rg_import_target`) e passes gráficos/compute (`PassDesc`, `rg_pass_desc_new`, `rg_add_pass`).
- **Dead-Pass Culling Reverso & Reciclagem de VRAM:** `rg_compile` executa varredura reversa eliminando passes cujas saídas não contribuem para um alvo externo ou `keep = true` (`rg_is_pass_culled`) e recicla FBOs físicos no `TargetPool` assim que a vida útil (`last_read`) de um alvo transiente expira (`rg_pool_reuse_count`).

### 4. Camada 4 — `ShadowAtlas` Transacional (`src/engine/gpu/shadow_atlas.rts`)
- Novo módulo `engine.gpu.shadow_atlas` com empacotamento 2D determinístico alinhado em células (`shadow_atlas_init`, `shadow_atlas_reset`, `shadow_atlas_allocate`).
- **Semântica *All-or-Nothing* com Rollback:** se qualquer tile de um lote falhar (`REFUSAL_TOO_LARGE`, `REFUSAL_TILE_BUDGET` ou `REFUSAL_NO_SPACE`), todas as marcações parciais do lote são desfeitas atomicamente.
- Inclui cálculo da menor potência de 2 ativa (`shadow_atlas_occupied_size`) e retângulo UV normalizado (`shadow_atlas_unit_rect`).

### 5. Paridade `--llvm` vs C99, Compilador, Arena & `str` (`src/codegen_llvm.rs`, `src/codegen_native.rs`, `src/sema.rs`, `src/main.rs`)
- **Fix de Stack Overflow (`0xC00000FD`) no `--llvm`:** todos os `alloca` de funções de usuário e de `@__rts_inflate_zlib` agora são içados estaticamente para o bloco `entry:`/`init:` via `entry_allocas`, e operadores lógicos `&&`/`||` usam avaliação curto-circuito real (evitando estouro de pilha em loops intensivos).
- **Correção de Sign-Extension em Retornos e Campos `u32` no `--llvm`:** funções `-> u32` e campos `u32` com o bit 31 ativo (ex.: cores ARGB `0xFF204060`) agora preservam semântica *unsigned* (`zext`) em comparações e conversões `as u64`.
- **Métodos Nativos de `str` & `StaticArena` até 1024 MB:** adicionados `str.len() -> usize` e `str.byte_at(idx: usize) -> u8` em C99/`--llvm`, além de suporte a `static_arena_mb` de `1..=1024` MB em `rts.toml` e override via `--arena-mb <N>` em `rtsc build` e `rtsc run`.
- **Intrínsecos `math::*` Completos no `--llvm` e C99:** adicionados `math::min`, `math::max`, `math::tanh`, `math::atan2` e `math::round` (em `math::*` e `core.math::*`).
- **Erro Estático `RTS-E0301` para Funções Indefinidas:** `rtsc check` agora intercepta chamadas a funções inexistentes (`UndefinedFunction`) antes da geração de código.

### 6. Expansões HAL: Janela, Input Raw/Analógico, Áudio Streaming/Ring, FileSystem e Rede Co-op
- **Janela & Input FPS/Controle:**
  - `WindowHost::native_handle() -> u64`: retorna o handle nativo (`HWND`) da janela aberta (ou `0` em modo headless).
  - `WindowHost::set_raw_mouse_input(enabled)` + `InputDevice::raw_mouse_dx() / raw_mouse_dy()`: captura deltas sub-pixel via Win32 `WM_INPUT` (`RegisterRawInputDevices`/`GetRawInputData`).
  - `InputDevice::gamepad_left_trigger() / gamepad_right_trigger()`: leitura analógica normalizada (`0.0..=1.0`) dos gatilhos XInput.
- **Áudio Hardware Ring & Streaming WAV:**
  - `AudioDevice::mixer_submit_pcm(samples, frame_count) -> bool`: envia frames PCM estéreo `i16` mixados diretamente para um anel de 4 buffers `waveOutWrite` (`winmm.dll`) sem bloquear o game loop.
  - `AudioDevice::mixer_stream_open / mixer_stream_update / mixer_stream_close`: streaming de áudio WAV em 4 slots com leitura incremental em disco.
- **`FileSystem::write_raw_len(path, src, byte_len) -> bool`**: grava exatamente `byte_len` bytes de uma slice `ReadSlice<u8>` / `MutSlice<u8>` em disco com validação de limites.
- **`NetworkSocket` Co-op:**
  - `udp_send_to_len` e `tcp_send_len` para envio parcial de pacotes a partir de buffers de arena pré-alocados.
  - Suporte a portas efêmeras (`udp_bind(0)`) com descoberta via `getsockname` (`net.local_port(sock)`), captura da porta do remetente (`net.udp_last_peer_port(sock)` e `net.udp_recv_from_peer(...)`) e `SO_REUSEADDR` em portas explícitas.

### 7. Reorganização Unificada em `src/tools/` & Novos Módulos Zero-Heap da Engine
- Todas as ferramentas e módulos utilitários foram consolidados em [`src/tools/`](./src/tools/) (`import tools.*` com compatibilidade retroativa para `import engine.*`):
  - [`src/tools/fbx_to_zpmesh.rts`](./src/tools/fbx_to_zpmesh.rts) (`module tools.fbx_to_zpmesh;`): conversor **Kaydara FBX Binary (`7400/7500`) → `.zpmesh v2`** implementado 100% em `.rts` puro (parser de nós FBX 32/64-bit, conversão IEEE-754 `f64` → `f32`, descompressão zlib, triangulação, tangentes de Lengyel e serialização `MAGIC_ZPM2` em ponto fixo `Q16.16`).
  - [`src/tools/pack_textures.rts`](./src/tools/pack_textures.rts) (`module tools.pack_textures;`): empacotador PBR `Color * (0.35 + 0.65 * AO)` em `.rts` puro via `fs.load_image_rgba`.
  - [`src/tools/toml_loader.rts`](./src/tools/toml_loader.rts) (`module tools.toml_loader;`): carregador declarativo de configurações TOML zero-heap (`toml_count_sections`, `toml_parse_i32`, `toml_parse_f32`, `toml_parse_bool`).
  - [`src/tools/zpmesh.rts`](./src/tools/zpmesh.rts), [`src/tools/diagnostics.rts`](./src/tools/diagnostics.rts), [`src/tools/json.rts`](./src/tools/json.rts), [`src/tools/collections.rts`](./src/tools/collections.rts) e [`src/tools/threads.rts`](./src/tools/threads.rts).
  - [`src/tools/bake_mesh.rs`](./src/tools/bake_mesh.rs) e [`src/tools/bake_textures.rs`](./src/tools/bake_textures.rs) (`rtsc bake-mesh` e `rtsc bake-textures`).
- **Novos Módulos de Gameplay / UI Imediata em `.rts` Puro:**
  - [`src/engine/core/coroutine.rts`](./src/engine/core/coroutine.rts): máquina de estados / corrotinas cooperativas sem heap (`StepMachine`, `step_wait`, `step_goto`, `step_finish`, `step_cancel`).
  - [`src/engine/physics/bvh.rts`](./src/engine/physics/bvh.rts): aceleração BVH 3D com `bvh_build`, `bvh_raycast` e `bvh_capsule_sweep`.
  - [`src/engine/ai/navmesh_3d.rts`](./src/engine/ai/navmesh_3d.rts): malha de navegação 3D multi-andar com `OffMeshLink` (rampas, escadas, portais, quedas) e busca A* (`nav3d_find_path`).
  - [`src/engine/ui/imgui_rts.rts`](./src/engine/ui/imgui_rts.rts): novos widgets imediatos zero-heap `ui_text_input` e `ui_dropdown`.

---

## Como Instalar e Testar

```bash
git clone https://github.com/LuizCorrea-Dev/RustTS.git
cd RustTS
cargo install --path .
rtsc --version
# rtsc 2.3.1-rts

cargo test
# 88 passed; 0 failed
```
