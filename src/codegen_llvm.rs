use crate::ast::*;
use std::collections::{HashMap, HashSet};

/// Gerador Direto de LLVM IR SSA (`rtsc --target=llvm-ir` Ã¢â‚¬â€ v2.4.0-rts Cycle 2 Phase 7).
/// Compila a AST tipada da RustTS diretamente para LLVM IR moderno (opaque pointers `ptr`,
/// LLVM 15Ã¢â‚¬â€œ22+), emitindo:
/// 1. Ponteiros `ptr noalias nocapture noundef align 64` para colunas SoA de 64 bytes.
/// 2. InstruÃƒÂ§ÃƒÂµes `fadd fast`, `fmul fast`, intrÃƒÂ­nsecos `@llvm.sqrt.f32`, `@llvm.sin.f32`,
///    `@llvm.cos.f32`, `@llvm.fabs.f32` e metadados de vetorizaÃƒÂ§ÃƒÂ£o `!llvm.loop.vectorize.width = 8`.
/// 3. CÃƒÂ³digo `.ll` 100% compatÃƒÂ­vel com compilaÃƒÂ§ÃƒÂ£o direta via `clang -x ir -O3 -mavx2 -mfma` sem C99.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaremetalArch {
    X86_64,
    Aarch64,
    UserspaceX86_64,
}

pub struct LlvmIrCodegen;

#[derive(Clone, Default)]
struct LlvmLoweringCtx {
    reg_counter: usize,
    label_counter: usize,
    mod_prefix: String,
    module_fn_names: HashSet<String>,
    extern_fns: HashMap<String, (Vec<bool>, Vec<String>, Option<String>)>,
    fn_return_types: HashMap<String, Option<String>>,
    fn_param_types: HashMap<String, Vec<String>>,
    fn_inout_masks: HashMap<String, Vec<bool>>,
    struct_field_indices: HashMap<(String, String), (usize, String)>,
    struct_field_slice_elems: HashMap<(String, String), String>,
    component_soa_fields: HashMap<(String, String), usize>,
    component_soa_field_types: HashMap<(String, String), String>,
    component_soa_lanes: HashMap<String, Vec<(usize, String)>>,
    var_ptrs: HashMap<String, (String, String)>,
    param_vals: HashMap<String, (String, String)>,
    local_struct_names: HashMap<String, String>,
    soa_columns: HashMap<String, String>,
    inout_params: HashSet<String>,
    slice_elems: HashMap<String, String>,
    hw_caps: HashMap<String, CapabilityKind>,
    hw_cap_addrs: HashMap<String, u64>,
    interrupt_handler_syms: HashMap<String, String>,
    task_entry_syms: HashMap<String, String>,
    syscall_entry_syms: HashMap<String, String>,
    preempt_handler_syms: HashMap<String, String>,
    baremetal_arch: Option<BaremetalArch>,
    const_scalars: HashMap<String, (String, String)>,
    const_arrays: HashMap<String, (String, String)>,
    unsigned_vars: HashSet<String>,
    unsigned_fns: HashSet<String>,
    unsigned_struct_fields: HashSet<(String, String)>,
    string_pool: Vec<(String, String, usize)>,
    loop_exit_stack: Vec<(String, String)>,
    block_terminated: bool,
    entry_allocas: String,
}

impl LlvmLoweringCtx {
    fn next_reg(&mut self) -> String {
        let id = self.reg_counter;
        self.reg_counter += 1;
        format!("%r{}", id)
    }

    fn next_label_id(&mut self) -> usize {
        let id = self.label_counter;
        self.label_counter += 1;
        id
    }

    fn intern_string(&mut self, s: &str) -> (String, usize) {
        for (glob, content, byte_len) in &self.string_pool {
            if content == s {
                return (glob.clone(), *byte_len);
            }
        }
        let id = self.string_pool.len();
        let glob = format!("@.str.{}", id);
        let byte_len = s.len() + 1;
        self.string_pool.push((glob.clone(), s.to_string(), byte_len));
        (glob, byte_len)
    }
}

impl LlvmIrCodegen {
    pub fn emit_llvm_ir(module: &Module) -> String {
        Self::emit_llvm_ir_with_arena_mb(module, 16)
    }

    pub fn emit_llvm_ir_with_arena_mb(module: &Module, static_arena_mb: usize) -> String {
        Self::emit_llvm_ir_internal(module, static_arena_mb, None)
    }

    pub fn emit_baremetal_llvm_ir(
        module: &Module,
        arch: BaremetalArch,
        static_arena_mb: usize,
    ) -> String {
        Self::emit_llvm_ir_internal(module, static_arena_mb, Some(arch))
    }

    fn emit_llvm_ir_internal(
        module: &Module,
        static_arena_mb: usize,
        baremetal: Option<BaremetalArch>,
    ) -> String {
        let mut out = String::new();
        let clamped_mb = static_arena_mb.clamp(1, 1024);
        let static_arena_bytes = clamped_mb * 1024 * 1024;
        let mod_name = if module.path.is_empty() {
            "root".to_string()
        } else {
            module.path.join("_")
        };

        let (datalayout, triple) = match baremetal {
            Some(BaremetalArch::X86_64) | Some(BaremetalArch::UserspaceX86_64) => (
                "e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128",
                "x86_64-unknown-none-elf",
            ),
            Some(BaremetalArch::Aarch64) => (
                "e-m:e-i8:8:32-i16:16:32-i64:64-i128:128-n32:64-S128",
                "aarch64-unknown-none-elf",
            ),
            None => {
                if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
                    (
                        "e-m:w-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128",
                        "x86_64-pc-windows-msvc",
                    )
                } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
                    (
                        "e-m:o-i64:64-i128:128-n32:64-S128",
                        "aarch64-apple-darwin",
                    )
                } else {
                    (
                        "e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128",
                        "x86_64-unknown-linux-gnu",
                    )
                }
            }
        };

        let target_banner = match baremetal {
            Some(BaremetalArch::X86_64) => "--target=baremetal-x86_64 (Freestanding ELF64 Kernel)",
            Some(BaremetalArch::Aarch64) => "--target=baremetal-aarch64 (Freestanding ELF64 Kernel)",
            Some(BaremetalArch::UserspaceX86_64) => {
                "--target=userspace-x86_64 (Freestanding ELF64 Ring-3 Binary)"
            }
            None => "--target=llvm-ir (Direct SSA & SIMD LLVM IR)",
        };

        out.push_str(&format!(
            "; ==========================================================================\n\
             ; Generated by rtsc 2.4.0-rts {}\n\
             ; Source Module: {}\n\
             ; Guarantees:\n\
             ;   1. Opaque Pointers (`ptr noalias align 64`) for 64B SoA Descriptors\n\
             ;   2. Fast-Math Vectorizable SSA Loops (`!llvm.loop.vectorize.width = 8`)\n\
             ;   3. Zero-Overhead Capability Stripping on Native C-ABI & Intrinsics\n\
             ; ==========================================================================\n\n\
             source_filename = \"{}.rts\"\n\
             target datalayout = \"{}\"\n\
             target triple = \"{}\"\n\n",
            target_banner,
            module.path.join("."),
            mod_name,
            datalayout,
            triple
        ));

        out.push_str("%rts_vec2_t = type { float, float }\n");
        out.push_str("%rts_vec3_t = type { float, float, float }\n");
        out.push_str("%rts_vec4_t = type { float, float, float, float }\n");
        out.push_str("%rts_quat_t = type { float, float, float, float }\n");
        out.push_str("%TimeStep_t = type { float }\n");
        out.push_str("%rts_slice_t = type { ptr, i64 }\n");
        out.push_str("%rts_str64_t = type { i32, [64 x i8] }\n");
        out.push_str("%rts_str128_t = type { i32, [128 x i8] }\n");
        out.push_str("%rts_str256_t = type { i32, [256 x i8] }\n");
        out.push_str("%rts_arena_t = type { ptr, i64, i64, i64 }\n");
        out.push_str("%rts_framebuffer_t = type { ptr, i32, i32, i32 }\n");
        if baremetal.is_none() {
            out.push_str("%rts_window_host_t = type { ptr, ptr, i32, i32, i32, i8, i8, i8, i8, i8, i8 }\n");
            out.push_str("%rts_input_device_t = type { [256 x i8], [256 x i8], i32, i32, i8, i8, i8, float, float, float, float, i8, i8, i16, i16, ptr, ptr, i8, i32, i32, i32, i32, i32, i8, i8, i8, i32, i32, float, float }\n");
            out.push_str("%rts_filesystem_t = type { i8 }\n");
            out.push_str("%rts_audio_device_t = type { i32, i8 }\n");
            out.push_str("%rts_audio_input_t = type { i32, i8, i8, ptr }\n");
            out.push_str("%rts_network_socket_t = type { i8, ptr }\n");
            out.push_str("%rts_monotonic_clock_t = type { i64, i64, i64, float, i8 }\n");
            out.push_str("%rts_wndclassexa_t = type { i32, i32, ptr, i32, i32, ptr, ptr, ptr, ptr, ptr, ptr, ptr }\n");
            out.push_str("%rts_msg_t = type { ptr, i32, i64, i64, i32, { i32, i32 } }\n");
            out.push_str("%rts_bmiheader_t = type { i32, i32, i32, i16, i16, i32, i32, i32, i32, i32, i32 }\n");
            out.push_str("%rts_point_t = type { i32, i32 }\n");
            out.push_str("%rts_rect_t = type { i32, i32, i32, i32 }\n");
            out.push_str("%rts_xinput_state_t = type { i32, i16, i8, i8, i16, i16, i16, i16 }\n");
            out.push_str("%rts_xinput_vib_t = type { i16, i16 }\n");
        }
        out.push('\n');

        let mut struct_field_indices: HashMap<(String, String), (usize, String)> = HashMap::new();
        let mut struct_field_slice_elems: HashMap<(String, String), String> = HashMap::new();
        let mut unsigned_struct_fields: HashSet<(String, String)> = HashSet::new();
        let mut component_soa_fields: HashMap<(String, String), usize> = HashMap::new();
        let mut component_soa_field_types: HashMap<(String, String), String> = HashMap::new();
        let mut component_soa_lanes: HashMap<String, Vec<(usize, String)>> = HashMap::new();

        // 1. EmissÃƒÂ£o de Tipos de Structs e Descritores SoA de 64 Bytes
        for item in &module.items {
            if let Item::Struct(s) = item {
                let mut field_tys = Vec::new();
                for (idx, f) in s.fields.iter().enumerate() {
                    if Self::is_unsigned_type_expr(&f.ty) {
                        unsigned_struct_fields.insert((s.name.clone(), f.name.clone()));
                    }
                    if let TypeExpr::Capability(cap) = &f.ty {
                        if matches!(cap.kind, CapabilityKind::MutSlice | CapabilityKind::ReadSlice) {
                            let elem_ll = cap
                                .slice_element_type()
                                .map(|et| Self::map_llvm_type(&et))
                                .unwrap_or_else(|| "i8".to_string());
                            struct_field_slice_elems
                                .insert((s.name.clone(), f.name.clone()), elem_ll);
                        }
                    }
                    let ll_ty = Self::map_llvm_type(&f.ty);
                    struct_field_indices
                        .insert((s.name.clone(), f.name.clone()), (idx, ll_ty.clone()));
                    field_tys.push(ll_ty);
                }
                out.push_str(&format!(
                    "%{}_t = type {{ {} }}\n",
                    s.name,
                    field_tys.join(", ")
                ));

                let is_comp = s
                    .attributes
                    .iter()
                    .any(|a| matches!(a, Attribute::Component | Attribute::ShaderShared));
                if is_comp {
                    let mut soa_ptrs = Vec::new();
                    let mut lanes_info: Vec<(usize, String)> = Vec::new();
                    let mut ptr_idx = 0usize;
                    for f in &s.fields {
                        match &f.ty {
                            TypeExpr::Math(m @ (MathType::Vec2 | MathType::Vec3 | MathType::Vec4 | MathType::Quat)) => {
                                let lanes = match m {
                                    MathType::Vec2 => &["x", "y"][..],
                                    MathType::Vec3 => &["x", "y", "z"][..],
                                    _ => &["x", "y", "z", "w"][..],
                                };
                                for lane in lanes {
                                    let fq = format!("{}.{}", f.name, lane);
                                    component_soa_fields.insert((s.name.clone(), fq.clone()), ptr_idx);
                                    component_soa_field_types
                                        .insert((s.name.clone(), fq), "float".to_string());
                                    if *lane == "x" {
                                        component_soa_fields
                                            .insert((s.name.clone(), f.name.clone()), ptr_idx);
                                        component_soa_field_types.insert(
                                            (s.name.clone(), f.name.clone()),
                                            "float".to_string(),
                                        );
                                    }
                                    lanes_info.push((ptr_idx, "float".to_string()));
                                    soa_ptrs.push("ptr".to_string());
                                    ptr_idx += 1;
                                }
                            }
                            _ => {
                                let f_ll = Self::map_llvm_type(&f.ty);
                                component_soa_fields
                                    .insert((s.name.clone(), f.name.clone()), ptr_idx);
                                component_soa_field_types
                                    .insert((s.name.clone(), f.name.clone()), f_ll.clone());
                                lanes_info.push((ptr_idx, f_ll));
                                soa_ptrs.push("ptr".to_string());
                                ptr_idx += 1;
                            }
                        }
                    }
                    // Ponteiro de handles + count (i64) + capacity (i64)
                    soa_ptrs.push("ptr".to_string());
                    soa_ptrs.push("i64".to_string());
                    soa_ptrs.push("i64".to_string());
                    component_soa_lanes.insert(s.name.clone(), lanes_info);
                    out.push_str(&format!(
                        "%{}_soa_column_t = type {{ {} }}\n",
                        s.name,
                        soa_ptrs.join(", ")
                    ));
                    if baremetal.is_some() {
                        out.push_str(&format!(
                            "@__rts_global_soa_col_{} = internal global ptr null, align 8\n",
                            s.name
                        ));
                    }
                }
            }
        }
        out.push('\n');

        // 2. DeclaraÃƒÂ§ÃƒÂµes IntrÃƒÂ­nsecas LLVM e C Runtime (ou somente LLVM intrinsics em bare-metal)
        out.push_str("; --- LLVM Hardware & Math Intrinsics ---\n");
        out.push_str("declare void @llvm.memcpy.p0.p0.i64(ptr, ptr, i64, i1)\n");
        out.push_str("declare void @llvm.memset.p0.i64(ptr, i8, i64, i1)\n");
        if baremetal.is_none() {
            out.push_str("declare i32 @printf(ptr nocapture noundef readonly, ...)\n");
            out.push_str("declare i32 @snprintf(ptr, i64, ptr, ...)\n");
            out.push_str("declare ptr @calloc(i64, i64)\n");
            out.push_str("declare void @free(ptr)\n");
            out.push_str("declare noalias ptr @_aligned_malloc(i64, i64)\n");
            out.push_str("declare void @_aligned_free(ptr)\n");
            out.push_str("declare ptr @fopen(ptr, ptr)\n");
            out.push_str("declare i32 @fseek(ptr, i32, i32)\n");
            out.push_str("declare i32 @ftell(ptr)\n");
            out.push_str("declare i64 @fread(ptr, i64, i64, ptr)\n");
            out.push_str("declare i64 @fwrite(ptr, i64, i64, ptr)\n");
            out.push_str("declare i32 @fclose(ptr)\n");
            out.push_str("declare i64 @strlen(ptr)\n");
            out.push_str("declare i32 @strcmp(ptr, ptr)\n");
            out.push_str("declare i32 @memcmp(ptr, ptr, i64)\n");
            out.push_str("declare i32 @CreateDirectoryA(ptr, ptr)\n");
            out.push_str("declare i32 @GetFileAttributesA(ptr)\n");
            out.push_str("declare ptr @FindFirstFileA(ptr, ptr)\n");
            out.push_str("declare i32 @FindNextFileA(ptr, ptr)\n");
            out.push_str("declare i32 @FindClose(ptr)\n");
            out.push_str("declare i32 @GetLastError()\n");
            out.push_str("declare i32 @GetSystemMetrics(i32)\n");
            out.push_str("declare ptr @GetModuleHandleA(ptr)\n");
            out.push_str("declare i64 @DefWindowProcA(ptr, i32, i64, i64)\n");
            out.push_str("declare void @PostQuitMessage(i32)\n");
            out.push_str("declare i16 @RegisterClassExA(ptr)\n");
            out.push_str("declare i32 @AdjustWindowRect(ptr, i32, i32)\n");
            out.push_str("declare ptr @CreateWindowExA(i32, ptr, ptr, i32, i32, i32, i32, i32, ptr, ptr, ptr, ptr)\n");
            out.push_str("declare i64 @SetWindowLongPtrA(ptr, i32, i64)\n");
            out.push_str("declare i32 @SetWindowPos(ptr, ptr, i32, i32, i32, i32, i32)\n");
            out.push_str("declare i32 @ClipCursor(ptr)\n");
            out.push_str("declare i32 @ShowCursor(i32)\n");
            out.push_str("declare i32 @SetCursorPos(i32, i32)\n");
            out.push_str("declare i32 @GetClientRect(ptr, ptr)\n");
            out.push_str("declare i32 @ClientToScreen(ptr, ptr)\n");
            out.push_str("declare ptr @GetForegroundWindow()\n");
            out.push_str("declare i32 @RegisterRawInputDevices(ptr, i32, i32)\n");
            out.push_str("declare i32 @GetRawInputData(ptr, i32, ptr, ptr, i32)\n");
            out.push_str("declare ptr @GetDC(ptr)\n");
            out.push_str("declare i32 @ReleaseDC(ptr, ptr)\n");
            out.push_str("declare i32 @DestroyWindow(ptr)\n");
            out.push_str("declare i32 @PeekMessageA(ptr, ptr, i32, i32, i32)\n");
            out.push_str("declare i32 @TranslateMessage(ptr)\n");
            out.push_str("declare i64 @DispatchMessageA(ptr)\n");
            out.push_str("declare i32 @StretchDIBits(ptr, i32, i32, i32, i32, i32, i32, i32, i32, ptr, ptr, i32, i32)\n");
            out.push_str("declare ptr @CreateSolidBrush(i32)\n");
            out.push_str("declare i32 @FillRect(ptr, ptr, ptr)\n");
            out.push_str("declare i32 @DeleteObject(ptr)\n");
            out.push_str("declare ptr @CreateFontA(i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, ptr)\n");
            out.push_str("declare ptr @SelectObject(ptr, ptr)\n");
            out.push_str("declare i32 @SetBkMode(ptr, i32)\n");
            out.push_str("declare i32 @SetTextColor(ptr, i32)\n");
            out.push_str("declare i32 @TextOutA(ptr, i32, i32, ptr, i32)\n");
            out.push_str("declare i16 @GetAsyncKeyState(i32)\n");
            out.push_str("declare i32 @GetCursorPos(ptr)\n");
            out.push_str("declare ptr @LoadLibraryA(ptr)\n");
            out.push_str("declare ptr @GetProcAddress(ptr, ptr)\n");
            out.push_str("declare i32 @PlaySoundA(ptr, ptr, i32)\n");
            out.push_str("declare i32 @QueryPerformanceFrequency(ptr)\n");
            out.push_str("declare i32 @QueryPerformanceCounter(ptr)\n");
            out.push_str("declare void @Sleep(i32)\n");
            out.push_str("declare ptr @GetCommandLineA()\n");
            out.push_str("declare ptr @strstr(ptr, ptr)\n");
            out.push_str("declare ptr @getenv(ptr)\n");
            out.push_str("declare float @llvm.sqrt.f32(float)\n");
            out.push_str("declare float @llvm.exp.f32(float)\n");
            out.push_str("declare float @llvm.sin.f32(float)\n");
            out.push_str("declare float @llvm.cos.f32(float)\n");
            out.push_str("declare float @llvm.fabs.f32(float)\n");
            out.push_str("declare float @llvm.floor.f32(float)\n");
            out.push_str("declare float @tanf(float)\n");
            out.push_str("declare float @tanhf(float)\n");
            out.push_str("declare float @asinf(float)\n");
            out.push_str("declare float @acosf(float)\n");
            out.push_str("declare float @atanf(float)\n");
            out.push_str("declare float @atan2f(float, float)\n");
            out.push_str("declare float @logf(float)\n");
            out.push_str("declare float @powf(float, float)\n");
            out.push_str("declare float @llvm.ceil.f32(float)\n");
            out.push_str("declare float @llvm.round.f32(float)\n");
            out.push_str("declare float @llvm.fmuladd.f32(float, float, float)\n");
            out.push_str("declare <8 x float> @llvm.fmuladd.v8f32(<8 x float>, <8 x float>, <8 x float>)\n");
        } else {
            out.push_str("declare float @llvm.sqrt.f32(float)\n");
            out.push_str("declare float @llvm.fabs.f32(float)\n");
            out.push_str("declare float @llvm.floor.f32(float)\n");
        }

        let mut module_fn_names: HashSet<String> = HashSet::new();
        let mut unsigned_fns: HashSet<String> = HashSet::new();
        let mut fn_return_types: HashMap<String, Option<String>> = HashMap::new();
        let mut fn_param_types: HashMap<String, Vec<String>> = HashMap::new();
        let mut fn_inout_masks: HashMap<String, Vec<bool>> = HashMap::new();
        let mut has_builtin_rhi_externs = false;
        let mut extern_fns: HashMap<String, (Vec<bool>, Vec<String>, Option<String>)> =
            HashMap::new();

        for item in &module.items {
            match item {
                Item::Function(f) => {
                    module_fn_names.insert(f.name.clone());
                    if f.return_type
                        .as_ref()
                        .map_or(false, Self::is_unsigned_type_expr)
                    {
                        unsigned_fns.insert(f.name.clone());
                    }
                    let ret_ll = f.return_type.as_ref().map(Self::map_llvm_type);
                    fn_return_types.insert(f.name.clone(), ret_ll);
                    let p_tys: Vec<String> = f
                        .params
                        .iter()
                        .map(Self::map_param_llvm_type)
                        .collect();
                    fn_param_types.insert(f.name.clone(), p_tys);
                    fn_inout_masks.insert(
                        f.name.clone(),
                        f.params.iter().map(|p| p.is_inout).collect(),
                    );
                }
                Item::ExternFn(ext) => {
                    if ext
                        .return_type
                        .as_ref()
                        .map_or(false, Self::is_unsigned_type_expr)
                    {
                        unsigned_fns.insert(ext.name.clone());
                    }
                    let mut cap_mask = Vec::new();
                    let mut runtime_tys = Vec::new();
                    for p in &ext.params {
                        if p.is_cap {
                            cap_mask.push(true);
                        } else {
                            cap_mask.push(false);
                            if p.is_inout {
                                runtime_tys.push("ptr".to_string());
                            } else {
                                runtime_tys.push(Self::map_llvm_type(&p.ty));
                            }
                        }
                    }
                    let ret_ll = ext.return_type.as_ref().map(Self::map_llvm_type);
                    let ret_str = ret_ll.clone().unwrap_or_else(|| "void".to_string());
                    if ext.name.starts_with("rtsc_vk_")
                        || ext.name.starts_with("rtsc_dx12_")
                        || ext.name.starts_with("rtsc_threads_")
                        || ext.name.starts_with("rtsc_window_")
                        || ext.name.starts_with("rtsc_mesh_")
                        || ext.name.starts_with("rtsc_time_")
                        || ext.name.starts_with("rtsc_audio_")
                    {
                        has_builtin_rhi_externs = true;
                    } else {
                        out.push_str(&format!(
                            "declare {} @{}({})\n",
                            ret_str,
                            ext.name,
                            runtime_tys.join(", ")
                        ));
                    }
                    extern_fns.insert(ext.name.clone(), (cap_mask, runtime_tys, ret_ll.clone()));
                    fn_inout_masks.insert(
                        ext.name.clone(),
                        ext.params.iter().map(|p| p.is_inout).collect(),
                    );
                    fn_return_types.insert(ext.name.clone(), ret_ll);
                }
                _ => {}
            }
        }
        if has_builtin_rhi_externs {
            out.push_str(
                r#"
; --- PREAMBULO RHI / MULTICORE NATIVO EM LLVM IR (ZERO C EXTERNO) ---
@g_llvm_poll_ticks = internal global i32 0, align 4

define internal i64 @rtsc_window_create(i32 %w, i32 %h) #0 {
entry:
  store i32 0, ptr @g_llvm_poll_ticks, align 4
  ret i64 1
}

define internal i1 @rtsc_window_poll(i64 %win, ptr %mx, ptr %my, ptr %btns, ptr %keys) #0 {
entry:
  store float 120.0, ptr %mx, align 4
  store float 80.0, ptr %my, align 4
  store i32 0, ptr %btns, align 4
  store i32 0, ptr %keys, align 4
  %cur = load i32, ptr @g_llvm_poll_ticks, align 4
  %nxt = add i32 %cur, 1
  store i32 %nxt, ptr @g_llvm_poll_ticks, align 4
  %cont = icmp sle i32 %nxt, 2
  ret i1 %cont
}

define internal i64 @rtsc_window_get_size_packed(i64 %win) #0 {
entry:
  ret i64 5497558139600
}

define internal i64 @rtsc_mesh_load_obj(ptr %0, i64 %1, i32 %2, i32 %3, i64 %4, i32 %5, i32 %6) #0 {
entry:
  ret i64 0
}

define internal i32 @rtsc_threads_init_pool(i32 %req) #0 {
entry:
  %cmp = icmp eq i32 %req, 0
  %res = select i1 %cmp, i32 8, i32 %req
  ret i32 %res
}

define internal void @rtsc_threads_wake_all(i64 %q_ptr, i32 %cnt) #0 {
entry:
  %has_q = icmp ne i64 %q_ptr, 0
  %has_c = icmp ugt i32 %cnt, 0
  %ok = and i1 %has_q, %has_c
  br i1 %ok, label %mark, label %done
mark:
  %p = inttoptr i64 %q_ptr to ptr
  %st_p = getelementptr inbounds i32, ptr %p, i64 3
  store i32 3, ptr %st_p, align 4
  br label %done
done:
  ret void
}

define internal void @rtsc_threads_Wait_idle() #0 {
entry:
  fence seq_cst
  ret void
}

define internal i64 @rtsc_vk_init_device(i64 %win, i32 %w, i32 %h, i1 %val) #0 {
entry:
  ret i64 1
}

define internal i64 @rtsc_vk_alloc_vram_arena(i64 %dev_h, i64 %size_bytes, ptr %out_buf_h, ptr %out_cpu_ptr) #0 {
entry:
  %mem = call noalias ptr @_aligned_malloc(i64 %size_bytes, i64 256)
  call void @llvm.memset.p0.i64(ptr %mem, i8 0, i64 %size_bytes, i1 false)
  %ptr_int = ptrtoint ptr %mem to i64
  %buf_id = add i64 %dev_h, 4096
  store i64 %buf_id, ptr %out_buf_h, align 8
  store i64 %ptr_int, ptr %out_cpu_ptr, align 8
  %heap_id = add i64 %dev_h, 8192
  ret i64 %heap_id
}

define internal i64 @rtsc_vk_begin_command_buffer(i64 %dev_h) #0 {
entry:
  ret i64 1
}

define internal void @rtsc_vk_cmd_image_barrier(i64 %c, i64 %t, i32 %b, i32 %a) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_bind_pipeline(i64 %c, i64 %p) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_bind_buffers(i64 %c, i64 %vb, i64 %vbo, i64 %ib, i64 %ibo, i64 %ub, i64 %ubo) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_draw_indexed(i64 %c, i32 %ic, i32 %fi, i32 %vo) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_bind_instance_buffer(i64 %c, i64 %inst_vbo_off) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_draw_indexed_instanced(i64 %c, i32 %ic, i32 %inst_cnt, i32 %fi, i32 %vo, i32 %first_inst) #0 {
entry:
  ret void
}

define internal i64 @rtsc_vk_load_texture(i64 %dev_h, ptr %path) #0 {
entry:
  ret i64 1
}

define internal i64 @rtsc_vk_create_texture_rgba_ptr(i64 %dev_h, i32 %w, i32 %h, i64 %rgba_ptr) #0 {
entry:
  ret i64 1
}

define internal void @rtsc_vk_cmd_bind_texture(i64 %c, i64 %tex_h) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_bind_pbr_textures(i64 %c, i64 %a, i64 %n, i64 %ao, i64 %m) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_bind_lights(i64 %c, i64 %ubo) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_bind_bones(i64 %c, i64 %ubo) #0 {
entry:
  ret void
}

define internal i64 @rtsc_vk_create_pipeline_from_spirv(i64 %dev_h, i64 %vs_ptr, i64 %vs_bytes, i64 %fs_ptr, i64 %fs_bytes, i32 %stride_bytes) #0 {
entry:
  ret i64 100
}

define internal float @rtsc_time_now_sec() #0 {
entry:
  ret float 0.0
}

define internal i1 @rtsc_audio_play_wav(ptr %path, i1 %loop_play) #0 {
entry:
  ret i1 true
}

define internal void @rtsc_audio_stop_all() #0 {
entry:
  ret void
}

define internal i32 @rtsc_vk_end_and_present(i64 %d, i64 %c) #0 {
entry:
  ret i32 0
}

@__rts_vk_buf_mem = internal global [256 x i64] zeroinitializer, align 8
@__rts_vk_buf_sz = internal global [256 x i32] zeroinitializer, align 4
@__rts_vk_buf_use = internal global [256 x i32] zeroinitializer, align 4
@__rts_vk_buf_next = internal global i32 1, align 4

@__rts_vk_fbo_mem = internal global [128 x i64] zeroinitializer, align 8
@__rts_vk_fbo_w = internal global [128 x i32] zeroinitializer, align 4
@__rts_vk_fbo_h = internal global [128 x i32] zeroinitializer, align 4
@__rts_vk_fbo_tex = internal global [512 x i32] zeroinitializer, align 4
@__rts_vk_fbo_next = internal global i32 1, align 4
@__rts_vk_tex_next = internal global i32 1000, align 4

@__rts_vk_pipe_keys = internal global [256 x i64] zeroinitializer, align 8
@__rts_vk_pipe_ids = internal global [256 x i32] zeroinitializer, align 4
@__rts_vk_pipe_cnt = internal global i32 0, align 4

@__rts_vk_comp_ktag = internal global [128 x i32] zeroinitializer, align 4
@__rts_vk_comp_next = internal global i32 1, align 4

@__rts_vk_rb_mem = internal global [128 x i64] zeroinitializer, align 8
@__rts_vk_rb_sz = internal global [128 x i32] zeroinitializer, align 4
@__rts_vk_rb_rdy = internal global [128 x i8] zeroinitializer, align 1
@__rts_vk_rb_next = internal global i32 1, align 4

@__rts_vk_pass_ms = internal global [64 x float] zeroinitializer, align 4
@__rts_vk_dev_state = internal global i32 0, align 4
@__rts_vk_dev_gen = internal global i32 1, align 4
@__rts_vk_geom_writes = internal global i32 0, align 4
@__rts_vk_tex_shapes = internal global i32 0, align 4
@__rts_vk_active_fbo = internal global i32 0, align 4

define internal i32 @rtsc_vk_create_buffer(i64 %dev_h, i32 %size_bytes, i32 %usage_flags) #0 {
entry:
  %bad = icmp sle i32 %size_bytes, 0
  br i1 %bad, label %ret0, label %alloc
alloc:
  %id = load i32, ptr @__rts_vk_buf_next, align 4
  %ov = icmp sge i32 %id, 256
  br i1 %ov, label %ret0, label %ok
ok:
  %nid = add i32 %id, 1
  store i32 %nid, ptr @__rts_vk_buf_next, align 4
  %sz64 = sext i32 %size_bytes to i64
  %asz = add i64 %sz64, 256
  %p = call noalias ptr @_aligned_malloc(i64 %asz, i64 256)
  call void @llvm.memset.p0.i64(ptr %p, i8 0, i64 %asz, i1 false)
  %pi = ptrtoint ptr %p to i64
  %id64 = sext i32 %id to i64
  %mp = getelementptr inbounds [256 x i64], ptr @__rts_vk_buf_mem, i64 0, i64 %id64
  %sp = getelementptr inbounds [256 x i32], ptr @__rts_vk_buf_sz, i64 0, i64 %id64
  %up = getelementptr inbounds [256 x i32], ptr @__rts_vk_buf_use, i64 0, i64 %id64
  store i64 %pi, ptr %mp, align 8
  store i32 %size_bytes, ptr %sp, align 4
  store i32 %usage_flags, ptr %up, align 4
  %gw = load i32, ptr @__rts_vk_geom_writes, align 4
  %gw1 = add i32 %gw, 1
  store i32 %gw1, ptr @__rts_vk_geom_writes, align 4
  ret i32 %id
ret0:
  ret i32 0
}

define internal i1 @rtsc_vk_update_buffer(i64 %dev_h, i32 %buf_h, i32 %offset_bytes, i64 %src_ptr, i32 %size_bytes) #0 {
entry:
  %lo = icmp sle i32 %buf_h, 0
  %hi = icmp sge i32 %buf_h, 256
  %on = icmp slt i32 %offset_bytes, 0
  %sn = icmp sle i32 %size_bytes, 0
  %pn = icmp eq i64 %src_ptr, 0
  %b0 = or i1 %lo, %hi
  %b1 = or i1 %on, %sn
  %b2 = or i1 %b0, %b1
  %bad = or i1 %b2, %pn
  br i1 %bad, label %retf, label %chk
chk:
  %id64 = sext i32 %buf_h to i64
  %mp = getelementptr inbounds [256 x i64], ptr @__rts_vk_buf_mem, i64 0, i64 %id64
  %sp = getelementptr inbounds [256 x i32], ptr @__rts_vk_buf_sz, i64 0, i64 %id64
  %base = load i64, ptr %mp, align 8
  %cap = load i32, ptr %sp, align 4
  %end = add i32 %offset_bytes, %size_bytes
  %ov = icmp sgt i32 %end, %cap
  %nb = icmp eq i64 %base, 0
  %bad2 = or i1 %ov, %nb
  br i1 %bad2, label %retf, label %copy
copy:
  %off64 = sext i32 %offset_bytes to i64
  %sz64 = sext i32 %size_bytes to i64
  %dst_i = add i64 %base, %off64
  %dp = inttoptr i64 %dst_i to ptr
  %src_p = inttoptr i64 %src_ptr to ptr
  call void @llvm.memcpy.p0.p0.i64(ptr %dp, ptr %src_p, i64 %sz64, i1 false)
  %gw = load i32, ptr @__rts_vk_geom_writes, align 4
  %gw1 = add i32 %gw, 1
  store i32 %gw1, ptr @__rts_vk_geom_writes, align 4
  ret i1 true
retf:
  ret i1 false
}

define internal void @rtsc_vk_destroy_buffer(i64 %dev_h, i32 %buf_h) #0 {
entry:
  %lo = icmp sle i32 %buf_h, 0
  %hi = icmp sge i32 %buf_h, 256
  %bad = or i1 %lo, %hi
  br i1 %bad, label %done, label %free_b
free_b:
  %id64 = sext i32 %buf_h to i64
  %mp = getelementptr inbounds [256 x i64], ptr @__rts_vk_buf_mem, i64 0, i64 %id64
  %sp = getelementptr inbounds [256 x i32], ptr @__rts_vk_buf_sz, i64 0, i64 %id64
  %base = load i64, ptr %mp, align 8
  %has = icmp ne i64 %base, 0
  br i1 %has, label %do_f, label %done
do_f:
  %p = inttoptr i64 %base to ptr
  call void @_aligned_free(ptr %p)
  store i64 0, ptr %mp, align 8
  store i32 0, ptr %sp, align 4
  br label %done
done:
  ret void
}

define internal i32 @rtsc_vk_create_render_target(i64 %dev_h, i32 %w, i32 %h, i32 %fmt, i1 %depth, i32 %samples, i1 %gbuf, i1 %stor) #0 {
entry:
  %bw = icmp sle i32 %w, 0
  %bh = icmp sle i32 %h, 0
  %bad = or i1 %bw, %bh
  br i1 %bad, label %ret0, label %alloc
alloc:
  %id = load i32, ptr @__rts_vk_fbo_next, align 4
  %ov = icmp sge i32 %id, 128
  br i1 %ov, label %ret0, label %ok
ok:
  %nid = add i32 %id, 1
  store i32 %nid, ptr @__rts_vk_fbo_next, align 4
  %id64 = sext i32 %id to i64
  %wp = getelementptr inbounds [128 x i32], ptr @__rts_vk_fbo_w, i64 0, i64 %id64
  %hp = getelementptr inbounds [128 x i32], ptr @__rts_vk_fbo_h, i64 0, i64 %id64
  %mp = getelementptr inbounds [128 x i64], ptr @__rts_vk_fbo_mem, i64 0, i64 %id64
  store i32 %w, ptr %wp, align 4
  store i32 %h, ptr %hp, align 4
  %px = mul i32 %w, %h
  %px64 = sext i32 %px to i64
  %by = mul i64 %px64, 4
  %p = call noalias ptr @_aligned_malloc(i64 %by, i64 64)
  call void @llvm.memset.p0.i64(ptr %p, i8 0, i64 %by, i1 false)
  %pi = ptrtoint ptr %p to i64
  store i64 %pi, ptr %mp, align 8
  %tbase = load i32, ptr @__rts_vk_tex_next, align 4
  %tnext = add i32 %tbase, 4
  store i32 %tnext, ptr @__rts_vk_tex_next, align 4
  %b4 = mul i32 %id, 4
  %b4_0 = sext i32 %b4 to i64
  %tp0 = getelementptr inbounds [512 x i32], ptr @__rts_vk_fbo_tex, i64 0, i64 %b4_0
  store i32 %tbase, ptr %tp0, align 4
  %b4_1i = add i32 %b4, 1
  %b4_2i = add i32 %b4, 2
  %b4_3i = add i32 %b4, 3
  %b4_1 = sext i32 %b4_1i to i64
  %b4_2 = sext i32 %b4_2i to i64
  %b4_3 = sext i32 %b4_3i to i64
  %tp1 = getelementptr inbounds [512 x i32], ptr @__rts_vk_fbo_tex, i64 0, i64 %b4_1
  %tp2 = getelementptr inbounds [512 x i32], ptr @__rts_vk_fbo_tex, i64 0, i64 %b4_2
  %tp3 = getelementptr inbounds [512 x i32], ptr @__rts_vk_fbo_tex, i64 0, i64 %b4_3
  %t1 = add i32 %tbase, 1
  %t2 = add i32 %tbase, 2
  %t3 = add i32 %tbase, 3
  %v1 = select i1 %gbuf, i32 %t1, i32 0
  %v2 = select i1 %gbuf, i32 %t2, i32 0
  %v3 = select i1 %depth, i32 %t3, i32 0
  store i32 %v1, ptr %tp1, align 4
  store i32 %v2, ptr %tp2, align 4
  store i32 %v3, ptr %tp3, align 4
  %ts = load i32, ptr @__rts_vk_tex_shapes, align 4
  %ts_add = select i1 %gbuf, i32 3, i32 1
  %ts1 = add i32 %ts, %ts_add
  store i32 %ts1, ptr @__rts_vk_tex_shapes, align 4
  ret i32 %id
ret0:
  ret i32 0
}

define internal i32 @rtsc_vk_framebuffer_texture(i64 %dev_h, i32 %fbo_h, i32 %slot) #0 {
entry:
  %lo = icmp sle i32 %fbo_h, 0
  %hi = icmp sge i32 %fbo_h, 128
  %slo = icmp slt i32 %slot, 0
  %shi = icmp sge i32 %slot, 4
  %b0 = or i1 %lo, %hi
  %b1 = or i1 %slo, %shi
  %bad = or i1 %b0, %b1
  br i1 %bad, label %ret0, label %ok
ok:
  %b4 = mul i32 %fbo_h, 4
  %idx = add i32 %b4, %slot
  %idx64 = sext i32 %idx to i64
  %tp = getelementptr inbounds [512 x i32], ptr @__rts_vk_fbo_tex, i64 0, i64 %idx64
  %v = load i32, ptr %tp, align 4
  ret i32 %v
ret0:
  ret i32 0
}

define internal void @rtsc_vk_destroy_framebuffer(i64 %dev_h, i32 %fbo_h) #0 {
entry:
  %lo = icmp sle i32 %fbo_h, 0
  %hi = icmp sge i32 %fbo_h, 128
  %bad = or i1 %lo, %hi
  br i1 %bad, label %done, label %ok
ok:
  %id64 = sext i32 %fbo_h to i64
  %mp = getelementptr inbounds [128 x i64], ptr @__rts_vk_fbo_mem, i64 0, i64 %id64
  %base = load i64, ptr %mp, align 8
  %has = icmp ne i64 %base, 0
  br i1 %has, label %do_f, label %done
do_f:
  %p = inttoptr i64 %base to ptr
  call void @_aligned_free(ptr %p)
  store i64 0, ptr %mp, align 8
  br label %done
done:
  ret void
}

define internal i32 @rtsc_vk_get_or_create_pipeline(i64 %dev_h, i32 %sh, i32 %lay, i32 %blend, i32 %cull, i32 %topo, i32 %flags) #0 {
entry:
  %k0 = zext i32 %sh to i64
  %k1 = zext i32 %lay to i64
  %k2 = zext i32 %blend to i64
  %k3 = zext i32 %cull to i64
  %k4 = zext i32 %topo to i64
  %k5 = zext i32 %flags to i64
  %s1 = shl i64 %k1, 12
  %s2 = shl i64 %k2, 20
  %s3 = shl i64 %k3, 28
  %s4 = shl i64 %k4, 36
  %s5 = shl i64 %k5, 44
  %o0 = or i64 %k0, %s1
  %o1 = or i64 %o0, %s2
  %o2 = or i64 %o1, %s3
  %o3 = or i64 %o2, %s4
  %key = or i64 %o3, %s5
  %cnt = load i32, ptr @__rts_vk_pipe_cnt, align 4
  %ip = alloca i32, align 4
  store i32 0, ptr %ip, align 4
  br label %cond
cond:
  %i = load i32, ptr %ip, align 4
  %lt = icmp slt i32 %i, %cnt
  br i1 %lt, label %body, label %insert
body:
  %i64 = sext i32 %i to i64
  %kp = getelementptr inbounds [256 x i64], ptr @__rts_vk_pipe_keys, i64 0, i64 %i64
  %kv = load i64, ptr %kp, align 8
  %eq = icmp eq i64 %kv, %key
  br i1 %eq, label %found, label %next
found:
  %idp = getelementptr inbounds [256 x i32], ptr @__rts_vk_pipe_ids, i64 0, i64 %i64
  %idv = load i32, ptr %idp, align 4
  ret i32 %idv
next:
  %in = add i32 %i, 1
  store i32 %in, ptr %ip, align 4
  br label %cond
insert:
  %c64 = sext i32 %cnt to i64
  %new_id = add i32 %cnt, 200
  %ncnt = add i32 %cnt, 1
  store i32 %ncnt, ptr @__rts_vk_pipe_cnt, align 4
  %nkp = getelementptr inbounds [256 x i64], ptr @__rts_vk_pipe_keys, i64 0, i64 %c64
  %nidp = getelementptr inbounds [256 x i32], ptr @__rts_vk_pipe_ids, i64 0, i64 %c64
  store i64 %key, ptr %nkp, align 8
  store i32 %new_id, ptr %nidp, align 4
  ret i32 %new_id
}

define internal void @rtsc_vk_cmd_begin_render_pass(i64 %cmd, i32 %fbo, i32 %cflags, float %r, float %g, float %b, float %a, float %d, i32 %cx, i32 %cy, i32 %cw, i32 %ch) #0 {
entry:
  store i32 %fbo, ptr @__rts_vk_active_fbo, align 4
  %has_c = and i32 %cflags, 1
  %do_c = icmp ne i32 %has_c, 0
  %f_ok0 = icmp sgt i32 %fbo, 0
  %f_ok1 = icmp slt i32 %fbo, 128
  %f_ok = and i1 %f_ok0, %f_ok1
  %go = and i1 %do_c, %f_ok
  br i1 %go, label %clr, label %done
clr:
  %id64 = sext i32 %fbo to i64
  %mp = getelementptr inbounds [128 x i64], ptr @__rts_vk_fbo_mem, i64 0, i64 %id64
  %wp = getelementptr inbounds [128 x i32], ptr @__rts_vk_fbo_w, i64 0, i64 %id64
  %hp = getelementptr inbounds [128 x i32], ptr @__rts_vk_fbo_h, i64 0, i64 %id64
  %base = load i64, ptr %mp, align 8
  %wv = load i32, ptr %wp, align 4
  %hv = load i32, ptr %hp, align 4
  %has_m = icmp ne i64 %base, 0
  br i1 %has_m, label %pack, label %done
pack:
  %rf = fmul float %r, 255.0
  %gf = fmul float %g, 255.0
  %bf = fmul float %b, 255.0
  %af = fmul float %a, 255.0
  %ri = fptosi float %rf to i32
  %gi = fptosi float %gf to i32
  %bi = fptosi float %bf to i32
  %ai = fptosi float %af to i32
  %rm = and i32 %ri, 255
  %gm = and i32 %gi, 255
  %bm = and i32 %bi, 255
  %am = and i32 %ai, 255
  %gs = shl i32 %gm, 8
  %bs = shl i32 %bm, 16
  %as = shl i32 %am, 24
  %c0 = or i32 %rm, %gs
  %c1 = or i32 %c0, %bs
  %rgba = or i32 %c1, %as
  %tot = mul i32 %wv, %hv
  %ptr = inttoptr i64 %base to ptr
  %ip = alloca i32, align 4
  store i32 0, ptr %ip, align 4
  br label %loop_c
loop_c:
  %i = load i32, ptr %ip, align 4
  %lt = icmp slt i32 %i, %tot
  br i1 %lt, label %body_c, label %done
body_c:
  %i64 = sext i32 %i to i64
  %ep = getelementptr inbounds i32, ptr %ptr, i64 %i64
  store i32 %rgba, ptr %ep, align 4
  %in = add i32 %i, 1
  store i32 %in, ptr %ip, align 4
  br label %loop_c
done:
  ret void
}

define internal void @rtsc_vk_cmd_end_render_pass(i64 %cmd) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_set_viewport(i64 %cmd, i32 %x, i32 %y, i32 %w, i32 %h) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_set_scissor(i64 %cmd, i1 %en, i32 %x, i32 %y, i32 %w, i32 %h) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_set_stencil_ref(i64 %cmd, i32 %ref) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_bind_vertex_buffer_h(i64 %cmd, i32 %slot, i32 %buf_h, i32 %off, i32 %stride) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_bind_index_buffer_h(i64 %cmd, i32 %buf_h, i32 %off) #0 {
entry:
  ret void
}

define internal i1 @rtsc_vk_cmd_bind_uniform_range_h(i64 %cmd, i32 %bind, i32 %buf_h, i32 %off256, i32 %sz) #0 {
entry:
  %rem = and i32 %off256, 255
  %al = icmp eq i32 %rem, 0
  %lo = icmp sgt i32 %buf_h, 0
  %hi = icmp slt i32 %buf_h, 256
  %sz_ok = icmp sgt i32 %sz, 0
  %b0 = and i1 %al, %lo
  %b1 = and i1 %hi, %sz_ok
  %ok = and i1 %b0, %b1
  ret i1 %ok
}

define internal void @rtsc_vk_cmd_draw_indexed_indirect_h(i64 %cmd, i32 %ibuf, i32 %ioff) #0 {
entry:
  ret void
}

define internal i32 @rtsc_vk_create_compute_program(i64 %dev_h, i32 %ktag, i32 %wx, i32 %wy, i32 %wz) #0 {
entry:
  %id = load i32, ptr @__rts_vk_comp_next, align 4
  %ov = icmp sge i32 %id, 128
  br i1 %ov, label %ret0, label %ok
ok:
  %nid = add i32 %id, 1
  store i32 %nid, ptr @__rts_vk_comp_next, align 4
  %id64 = sext i32 %id to i64
  %kp = getelementptr inbounds [128 x i32], ptr @__rts_vk_comp_ktag, i64 0, i64 %id64
  store i32 %ktag, ptr %kp, align 4
  ret i32 %id
ret0:
  ret i32 0
}

define internal i1 @rtsc_vk_cmd_dispatch_compute(i64 %cmd, i32 %comp_h, i32 %b0k, i32 %b0r, i32 %b0o, i32 %b0s, i32 %b1k, i32 %b1r, i32 %b1o, i32 %b1s, i32 %gx, i32 %gy, i32 %gz) #0 {
entry:
  %clo = icmp sle i32 %comp_h, 0
  %chi = icmp sge i32 %comp_h, 128
  %gbad = icmp sle i32 %gx, 0
  %b0 = or i1 %clo, %chi
  %bad = or i1 %b0, %gbad
  br i1 %bad, label %retf, label %chk_b0
chk_b0:
  %c64 = sext i32 %comp_h to i64
  %kp = getelementptr inbounds [128 x i32], ptr @__rts_vk_comp_ktag, i64 0, i64 %c64
  %ktag = load i32, ptr %kp, align 4
  %r0_ok0 = icmp sgt i32 %b0r, 0
  %r0_ok1 = icmp slt i32 %b0r, 256
  %r0_ok = and i1 %r0_ok0, %r0_ok1
  br i1 %r0_ok, label %load_b0, label %ret_ok
load_b0:
  %r0_64 = sext i32 %b0r to i64
  %mp0 = getelementptr inbounds [256 x i64], ptr @__rts_vk_buf_mem, i64 0, i64 %r0_64
  %sp0 = getelementptr inbounds [256 x i32], ptr @__rts_vk_buf_sz, i64 0, i64 %r0_64
  %base0 = load i64, ptr %mp0, align 8
  %sz0 = load i32, ptr %sp0, align 4
  %has0 = icmp ne i64 %base0, 0
  br i1 %has0, label %exec_k, label %retf
exec_k:
  %off0_64 = sext i32 %b0o to i64
  %addr0 = add i64 %base0, %off0_64
  %ptr0 = inttoptr i64 %addr0 to ptr
  %use_sz = select i1 true, i32 %b0s, i32 %sz0
  %sz_pos = icmp sgt i32 %b0s, 0
  %act_sz = select i1 %sz_pos, i32 %b0s, i32 %sz0
  %is_k1 = icmp eq i32 %ktag, 1
  br i1 %is_k1, label %k1_init, label %chk_k2
k1_init:
  %n_part = sdiv i32 %act_sz, 32
  %ip = alloca i32, align 4
  store i32 0, ptr %ip, align 4
  br label %k1_cond
k1_cond:
  %i = load i32, ptr %ip, align 4
  %lt = icmp slt i32 %i, %n_part
  br i1 %lt, label %k1_body, label %ret_ok
k1_body:
  %b_idx = mul i32 %i, 8
  %b0_64 = sext i32 %b_idx to i64
  %b1_i = add i32 %b_idx, 1
  %b2_i = add i32 %b_idx, 2
  %b3_i = add i32 %b_idx, 3
  %b4_i = add i32 %b_idx, 4
  %b5_i = add i32 %b_idx, 5
  %b6_i = add i32 %b_idx, 6
  %b1_64 = sext i32 %b1_i to i64
  %b2_64 = sext i32 %b2_i to i64
  %b3_64 = sext i32 %b3_i to i64
  %b4_64 = sext i32 %b4_i to i64
  %b5_64 = sext i32 %b5_i to i64
  %b6_64 = sext i32 %b6_i to i64
  %px_p = getelementptr inbounds float, ptr %ptr0, i64 %b0_64
  %py_p = getelementptr inbounds float, ptr %ptr0, i64 %b1_64
  %pz_p = getelementptr inbounds float, ptr %ptr0, i64 %b2_64
  %life_p = getelementptr inbounds float, ptr %ptr0, i64 %b3_64
  %vx_p = getelementptr inbounds float, ptr %ptr0, i64 %b4_64
  %vy_p = getelementptr inbounds float, ptr %ptr0, i64 %b5_64
  %vz_p = getelementptr inbounds float, ptr %ptr0, i64 %b6_64
  %px = load float, ptr %px_p, align 4
  %py = load float, ptr %py_p, align 4
  %pz = load float, ptr %pz_p, align 4
  %life = load float, ptr %life_p, align 4
  %vx = load float, ptr %vx_p, align 4
  %vy = load float, ptr %vy_p, align 4
  %vz = load float, ptr %vz_p, align 4
  %dx = fmul float %vx, 1.562500e-02
  %dy = fmul float %vy, 1.562500e-02
  %dz = fmul float %vz, 1.562500e-02
  %npx = fadd float %px, %dx
  %npy = fadd float %py, %dy
  %npz = fadd float %pz, %dz
  %nlife = fsub float %life, 1.562500e-02
  store float %npx, ptr %px_p, align 4
  store float %npy, ptr %py_p, align 4
  store float %npz, ptr %pz_p, align 4
  store float %nlife, ptr %life_p, align 4
  %in = add i32 %i, 1
  store i32 %in, ptr %ip, align 4
  br label %k1_cond
chk_k2:
  %is_k2 = icmp eq i32 %ktag, 2
  br i1 %is_k2, label %k2_init, label %ret_ok
k2_init:
  %n_flt = sdiv i32 %act_sz, 4
  %jp = alloca i32, align 4
  store i32 0, ptr %jp, align 4
  br label %k2_cond
k2_cond:
  %j = load i32, ptr %jp, align 4
  %jlt = icmp slt i32 %j, %n_flt
  br i1 %jlt, label %k2_body, label %ret_ok
k2_body:
  %j64 = sext i32 %j to i64
  %fp = getelementptr inbounds float, ptr %ptr0, i64 %j64
  %fv = load float, ptr %fp, align 4
  %fm = fmul float %fv, 2.0
  %fa = fadd float %fm, 1.0
  store float %fa, ptr %fp, align 4
  %jn = add i32 %j, 1
  store i32 %jn, ptr %jp, align 4
  br label %k2_cond
ret_ok:
  ret i1 true
retf:
  ret i1 false
}

define internal i1 @rtsc_vk_cmd_dispatch_compute_indirect(i64 %cmd, i32 %comp_h, i32 %b0k, i32 %b0r, i32 %b1k, i32 %b1r, i32 %ibuf, i32 %ioff) #0 {
entry:
  %r = call i1 @rtsc_vk_cmd_dispatch_compute(i64 %cmd, i32 %comp_h, i32 %b0k, i32 %b0r, i32 0, i32 0, i32 %b1k, i32 %b1r, i32 0, i32 0, i32 1, i32 1, i32 1)
  ret i1 %r
}

define internal i32 @rtsc_vk_request_buffer_readback(i64 %dev_h, i32 %buf_h, i32 %off, i32 %sz) #0 {
entry:
  %lo = icmp sle i32 %buf_h, 0
  %hi = icmp sge i32 %buf_h, 256
  %sz_bad = icmp sle i32 %sz, 0
  %b0 = or i1 %lo, %hi
  %bad = or i1 %b0, %sz_bad
  br i1 %bad, label %ret0, label %ok
ok:
  %b64 = sext i32 %buf_h to i64
  %mp = getelementptr inbounds [256 x i64], ptr @__rts_vk_buf_mem, i64 0, i64 %b64
  %base = load i64, ptr %mp, align 8
  %nb = icmp eq i64 %base, 0
  br i1 %nb, label %ret0, label %alloc_rb
alloc_rb:
  %rid = load i32, ptr @__rts_vk_rb_next, align 4
  %nrid = add i32 %rid, 1
  store i32 %nrid, ptr @__rts_vk_rb_next, align 4
  %r64 = sext i32 %rid to i64
  %sz64 = sext i32 %sz to i64
  %off64 = sext i32 %off to i64
  %p = call noalias ptr @_aligned_malloc(i64 %sz64, i64 64)
  %src_i = add i64 %base, %off64
  %sp = inttoptr i64 %src_i to ptr
  call void @llvm.memcpy.p0.p0.i64(ptr %p, ptr %sp, i64 %sz64, i1 false)
  %pi = ptrtoint ptr %p to i64
  %rmp = getelementptr inbounds [128 x i64], ptr @__rts_vk_rb_mem, i64 0, i64 %r64
  %rsp = getelementptr inbounds [128 x i32], ptr @__rts_vk_rb_sz, i64 0, i64 %r64
  %rrp = getelementptr inbounds [128 x i8], ptr @__rts_vk_rb_rdy, i64 0, i64 %r64
  store i64 %pi, ptr %rmp, align 8
  store i32 %sz, ptr %rsp, align 4
  store i8 1, ptr %rrp, align 1
  ret i32 %rid
ret0:
  ret i32 0
}

define internal i32 @rtsc_vk_request_texture_readback(i64 %dev_h, i32 %fbo_h, i32 %x, i32 %y, i32 %w, i32 %h) #0 {
entry:
  %bw = icmp sle i32 %w, 0
  %bh = icmp sle i32 %h, 0
  %bad = or i1 %bw, %bh
  br i1 %bad, label %ret0, label %alloc_rb
alloc_rb:
  %rid = load i32, ptr @__rts_vk_rb_next, align 4
  %nrid = add i32 %rid, 1
  store i32 %nrid, ptr @__rts_vk_rb_next, align 4
  %r64 = sext i32 %rid to i64
  %px = mul i32 %w, %h
  %sz = mul i32 %px, 4
  %sz64 = sext i32 %sz to i64
  %p = call noalias ptr @_aligned_malloc(i64 %sz64, i64 64)
  call void @llvm.memset.p0.i64(ptr %p, i8 0, i64 %sz64, i1 false)
  %f_ok0 = icmp sgt i32 %fbo_h, 0
  %f_ok1 = icmp slt i32 %fbo_h, 128
  %f_ok = and i1 %f_ok0, %f_ok1
  br i1 %f_ok, label %copy_fbo, label %save_rb
copy_fbo:
  %f64 = sext i32 %fbo_h to i64
  %fmp = getelementptr inbounds [128 x i64], ptr @__rts_vk_fbo_mem, i64 0, i64 %f64
  %fbase = load i64, ptr %fmp, align 8
  %has_f = icmp ne i64 %fbase, 0
  br i1 %has_f, label %do_cf, label %save_rb
do_cf:
  %fp = inttoptr i64 %fbase to ptr
  call void @llvm.memcpy.p0.p0.i64(ptr %p, ptr %fp, i64 %sz64, i1 false)
  br label %save_rb
save_rb:
  %pi = ptrtoint ptr %p to i64
  %rmp = getelementptr inbounds [128 x i64], ptr @__rts_vk_rb_mem, i64 0, i64 %r64
  %rsp = getelementptr inbounds [128 x i32], ptr @__rts_vk_rb_sz, i64 0, i64 %r64
  %rrp = getelementptr inbounds [128 x i8], ptr @__rts_vk_rb_rdy, i64 0, i64 %r64
  store i64 %pi, ptr %rmp, align 8
  store i32 %sz, ptr %rsp, align 4
  store i8 1, ptr %rrp, align 1
  ret i32 %rid
ret0:
  ret i32 0
}

define internal i1 @rtsc_vk_poll_readback(i64 %dev_h, i32 %rb_h) #0 {
entry:
  %lo = icmp sle i32 %rb_h, 0
  %hi = icmp sge i32 %rb_h, 128
  %bad = or i1 %lo, %hi
  br i1 %bad, label %retf, label %ok
ok:
  %r64 = sext i32 %rb_h to i64
  %rrp = getelementptr inbounds [128 x i8], ptr @__rts_vk_rb_rdy, i64 0, i64 %r64
  %v = load i8, ptr %rrp, align 1
  %r = icmp ne i8 %v, 0
  ret i1 %r
retf:
  ret i1 false
}

define internal i32 @rtsc_vk_take_readback(i64 %dev_h, i32 %rb_h, i64 %dst_ptr, i32 %max_b) #0 {
entry:
  %lo = icmp sle i32 %rb_h, 0
  %hi = icmp sge i32 %rb_h, 128
  %dn = icmp eq i64 %dst_ptr, 0
  %mn = icmp sle i32 %max_b, 0
  %b0 = or i1 %lo, %hi
  %b1 = or i1 %dn, %mn
  %bad = or i1 %b0, %b1
  br i1 %bad, label %ret0, label %chk
chk:
  %r64 = sext i32 %rb_h to i64
  %rmp = getelementptr inbounds [128 x i64], ptr @__rts_vk_rb_mem, i64 0, i64 %r64
  %rsp = getelementptr inbounds [128 x i32], ptr @__rts_vk_rb_sz, i64 0, i64 %r64
  %rrp = getelementptr inbounds [128 x i8], ptr @__rts_vk_rb_rdy, i64 0, i64 %r64
  %rdy = load i8, ptr %rrp, align 1
  %base = load i64, ptr %rmp, align 8
  %sz = load i32, ptr %rsp, align 4
  %is_rdy = icmp ne i8 %rdy, 0
  %has_b = icmp ne i64 %base, 0
  %go = and i1 %is_rdy, %has_b
  br i1 %go, label %take, label %ret0
take:
  %lt = icmp slt i32 %sz, %max_b
  %cp = select i1 %lt, i32 %sz, i32 %max_b
  %cp64 = sext i32 %cp to i64
  %dp = inttoptr i64 %dst_ptr to ptr
  %sp = inttoptr i64 %base to ptr
  call void @llvm.memcpy.p0.p0.i64(ptr %dp, ptr %sp, i64 %cp64, i1 false)
  call void @_aligned_free(ptr %sp)
  store i64 0, ptr %rmp, align 8
  store i32 0, ptr %rsp, align 4
  store i8 0, ptr %rrp, align 1
  ret i32 %cp
ret0:
  ret i32 0
}

define internal void @rtsc_vk_timer_begin_pass(i64 %dev_h, i32 %pass_idx) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_timer_end_pass(i64 %dev_h, i32 %pass_idx) #0 {
entry:
  %ok0 = icmp sge i32 %pass_idx, 0
  %ok1 = icmp slt i32 %pass_idx, 64
  %ok = and i1 %ok0, %ok1
  br i1 %ok, label %st, label %done
st:
  %p64 = sext i32 %pass_idx to i64
  %pp = getelementptr inbounds [64 x float], ptr @__rts_vk_pass_ms, i64 0, i64 %p64
  store float 0.125000, ptr %pp, align 4
  br label %done
done:
  ret void
}

define internal float @rtsc_vk_timer_last_pass_ms(i64 %dev_h, i32 %pass_idx) #0 {
entry:
  %ok0 = icmp sge i32 %pass_idx, 0
  %ok1 = icmp slt i32 %pass_idx, 64
  %ok = and i1 %ok0, %ok1
  br i1 %ok, label %ld, label %ret0
ld:
  %p64 = sext i32 %pass_idx to i64
  %pp = getelementptr inbounds [64 x float], ptr @__rts_vk_pass_ms, i64 0, i64 %p64
  %v = load float, ptr %pp, align 4
  ret float %v
ret0:
  ret float 0.0
}

define internal i32 @rtsc_vk_device_state(i64 %dev_h) #0 {
entry:
  %v = load i32, ptr @__rts_vk_dev_state, align 4
  ret i32 %v
}

define internal void @rtsc_vk_simulate_device_lost(i64 %dev_h) #0 {
entry:
  store i32 1, ptr @__rts_vk_dev_state, align 4
  ret void
}

define internal i1 @rtsc_vk_begin_device_frame(i64 %dev_h) #0 {
entry:
  %st = load i32, ptr @__rts_vk_dev_state, align 4
  %is_lost = icmp eq i32 %st, 1
  br i1 %is_lost, label %to_rec, label %chk_live
to_rec:
  store i32 2, ptr @__rts_vk_dev_state, align 4
  ret i1 false
chk_live:
  %live = icmp eq i32 %st, 0
  ret i1 %live
}

define internal i1 @rtsc_vk_recover_device(i64 %dev_h) #0 {
entry:
  %st = load i32, ptr @__rts_vk_dev_state, align 4
  %dead = icmp eq i32 %st, 3
  br i1 %dead, label %retf, label %rec
rec:
  store i32 0, ptr @__rts_vk_dev_state, align 4
  store i32 0, ptr @__rts_vk_pipe_cnt, align 4
  %g = load i32, ptr @__rts_vk_dev_gen, align 4
  %g1 = add i32 %g, 1
  store i32 %g1, ptr @__rts_vk_dev_gen, align 4
  ret i1 true
retf:
  ret i1 false
}

define internal i32 @rtsc_vk_device_generation(i64 %dev_h) #0 {
entry:
  %g = load i32, ptr @__rts_vk_dev_gen, align 4
  ret i32 %g
}

define internal i32 @rtsc_vk_geometry_writes(i64 %dev_h) #0 {
entry:
  %v = load i32, ptr @__rts_vk_geom_writes, align 4
  ret i32 %v
}

define internal i32 @rtsc_vk_texture_shapes(i64 %dev_h) #0 {
entry:
  %v = load i32, ptr @__rts_vk_tex_shapes, align 4
  ret i32 %v
}

define internal void @rtsc_vk_destroy_texture(i64 %dev_h, i64 %tex_h) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_set_clear_color(i64 %dev_h, float %r, float %g, float %b, float %a) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_begin_shadow_pass(i64 %cmd_h, i32 %shadow_fbo, i64 %light_vp_off) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_end_shadow_pass(i64 %cmd_h) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_set_postprocess_params(i64 %dev_h, float %exposure, float %bloom, float %vignette) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_set_msaa_samples(i64 %dev_h, i32 %samples) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_draw_rect_2d(i64 %cmd_h, float %x, float %y, float %w, float %h, i32 %color_rgba) #0 {
entry:
  ret void
}

define internal void @rtsc_vk_cmd_draw_text_2d(i64 %cmd_h, float %x, float %y, float %scale, i32 %color_rgba, ptr %text) #0 {
entry:
  ret void
}

define internal i64 @rtsc_dx12_init_device(i64 %win, i32 %w, i32 %h, i1 %val) #0 {
entry:
  %r = call i64 @rtsc_vk_init_device(i64 %win, i32 %w, i32 %h, i1 %val)
  ret i64 %r
}

define internal i64 @rtsc_dx12_alloc_vram_arena(i64 %dev_h, i64 %sz, ptr %ob, ptr %oc) #0 {
entry:
  %r = call i64 @rtsc_vk_alloc_vram_arena(i64 %dev_h, i64 %sz, ptr %ob, ptr %oc)
  ret i64 %r
}

define internal i64 @rtsc_dx12_begin_command_list(i64 %dev_h) #0 {
entry:
  ret i64 1
}

define internal void @rtsc_dx12_cmd_resource_barrier(i64 %c, i64 %t, i32 %b, i32 %a) #0 {
entry:
  ret void
}

define internal void @rtsc_dx12_cmd_set_pipeline_state(i64 %c, i64 %p) #0 {
entry:
  ret void
}

define internal void @rtsc_dx12_cmd_bind_buffers(i64 %c, i64 %vb, i64 %vbo, i64 %ib, i64 %ibo, i64 %ub, i64 %ubo) #0 {
entry:
  ret void
}

define internal void @rtsc_dx12_cmd_draw_indexed_instanced(i64 %c, i32 %ic, i32 %fi, i32 %vo) #0 {
entry:
  ret void
}

define internal i32 @rtsc_dx12_execute_and_present(i64 %d, i64 %c) #0 {
entry:
  ret i32 0
}
"#,
            );
        }
        out.push('\n');

        let mut global_string_pool: Vec<(String, String, usize)> = Vec::new();
        // Format strings padrÃƒÂ£o para `io::println`, `io::print_f32`, `io::print_i32`, `io::print_u32`
        global_string_pool.push(("@.str.fmt_ln".to_string(), "%s\n".to_string(), 4));
        global_string_pool.push(("@.str.fmt_f32".to_string(), "%s%.2f\n".to_string(), 8));
        global_string_pool.push(("@.str.fmt_i32".to_string(), "%s%d\n".to_string(), 6));
        global_string_pool.push(("@.str.fmt_u32".to_string(), "%s%u\n".to_string(), 6));

        // 2.5. EmissÃƒÂ£o de Constantes de MÃƒÂ³dulo (`const NAME: Type = Expr;`)
        let mut const_scalars: HashMap<String, (String, String)> = HashMap::new();
        let mut const_arrays: HashMap<String, (String, String)> = HashMap::new();
        let mut const_unsigned: HashSet<String> = HashSet::new();
        let mut const_ast_vals: HashMap<String, Expr> = HashMap::new();
        let mut emitted_const_header = false;
        for item in &module.items {
            if let Item::Const(c) = item {
                if Self::is_unsigned_type_expr(&c.ty) {
                    const_unsigned.insert(c.name.clone());
                }
                match &c.ty {
                    TypeExpr::Array(elem_ty, len) => {
                        let elem_ll = Self::map_llvm_type(elem_ty);
                        let arr_ll_ty = format!("[{} x {}]", len, elem_ll);
                        let glob_name = format!("@{}", c.name);
                        let mut elem_entries = Vec::new();
                        if let Expr::ArrayLit { elements, .. } = &c.value {
                            for el in elements {
                                let lit = Self::eval_const_llvm_lit(
                                    el,
                                    &elem_ll,
                                    &const_ast_vals,
                                );
                                elem_entries.push(format!("{} {}", elem_ll, lit));
                            }
                        }
                        if !emitted_const_header {
                            out.push_str("; --- Module Immutable Constants ---\n");
                            emitted_const_header = true;
                        }
                        let elem_align = Self::llvm_align_for_ty(&elem_ll);
                        if elem_entries.len() == *len {
                            out.push_str(&format!(
                                "{} = internal constant {} [{}], align {}\n",
                                glob_name,
                                arr_ll_ty,
                                elem_entries.join(", "),
                                elem_align
                            ));
                        } else {
                            out.push_str(&format!(
                                "{} = internal constant {} zeroinitializer, align {}\n",
                                glob_name, arr_ll_ty, elem_align
                            ));
                        }
                        const_arrays.insert(c.name.clone(), (glob_name, arr_ll_ty));
                    }
                    TypeExpr::Primitive(PrimitiveType::Str) => {
                        let glob = format!("@.str.const.{}", c.name);
                        let s_val = if let Expr::StringLit(s, _) = &c.value {
                            Self::unescape_rts_string(s)
                        } else {
                            String::new()
                        };
                        let byte_len = s_val.len() + 1;
                        global_string_pool.push((glob.clone(), s_val, byte_len));
                        const_scalars.insert(c.name.clone(), (glob, "ptr".to_string()));
                    }
                    other => {
                        let ll_ty = Self::map_llvm_type(other);
                        let folded = Self::fold_const_expr(&c.value, &const_ast_vals);
                        const_ast_vals.insert(c.name.clone(), folded.clone());
                        let lit = Self::eval_const_llvm_lit(&folded, &ll_ty, &const_ast_vals);
                        if !emitted_const_header {
                            out.push_str("; --- Module Immutable Constants ---\n");
                            emitted_const_header = true;
                        }
                        let align = match ll_ty.as_str() {
                            "i64" | "double" => 8,
                            "i16" => 2,
                            "i8" | "i1" => 1,
                            _ => 4,
                        };
                        out.push_str(&format!(
                            "@{} = internal constant {} {}, align {}\n",
                            c.name, ll_ty, lit, align
                        ));
                        const_scalars.insert(c.name.clone(), (lit, ll_ty));
                    }
                }
            }
        }
        if emitted_const_header {
            out.push('\n');
        }

        let mut functions_ir = String::new();
        let mut interrupt_handler_syms: HashMap<String, String> = HashMap::new();
        let mut task_entry_syms: HashMap<String, String> = HashMap::new();
        let mut syscall_entry_syms: HashMap<String, String> = HashMap::new();
        let mut preempt_handler_syms: HashMap<String, String> = HashMap::new();
        if baremetal.is_none() {
            Self::emit_fixed_string_helpers(&mut functions_ir);
            Self::emit_hal_helpers(&mut functions_ir, static_arena_bytes);
        } else {
            Self::emit_baremetal_helpers(&mut functions_ir, static_arena_bytes, baremetal.unwrap());
            for item in &module.items {
                if let Item::Function(f) = item {
                    if f.is_interrupt_handler() {
                        interrupt_handler_syms.insert(
                            f.name.clone(),
                            format!("@__rts_isr_{}_{}", mod_name, f.name),
                        );
                    }
                    Self::collect_task_entry_syms_in_stmts(&f.body, &mod_name, &mut task_entry_syms);
                    Self::collect_syscall_entry_syms_in_stmts(&f.body, &mod_name, &mut syscall_entry_syms);
                    Self::collect_preempt_handler_syms_in_stmts(&f.body, &mod_name, &mut preempt_handler_syms);
                }
            }
        }

        // 3. EmissÃƒÂ£o de FunÃƒÂ§ÃƒÂµes (`define dso_local ...`)
        for item in &module.items {
            if let Item::Function(f) = item {
                let mut ctx = LlvmLoweringCtx {
                    reg_counter: 0,
                    label_counter: 0,
                    mod_prefix: mod_name.clone(),
                    module_fn_names: module_fn_names.clone(),
                    extern_fns: extern_fns.clone(),
                    fn_return_types: fn_return_types.clone(),
                    fn_param_types: fn_param_types.clone(),
                    fn_inout_masks: fn_inout_masks.clone(),
                    struct_field_indices: struct_field_indices.clone(),
                    struct_field_slice_elems: struct_field_slice_elems.clone(),
                    component_soa_fields: component_soa_fields.clone(),
                    component_soa_field_types: component_soa_field_types.clone(),
                    component_soa_lanes: component_soa_lanes.clone(),
                    interrupt_handler_syms: interrupt_handler_syms.clone(),
                    task_entry_syms: task_entry_syms.clone(),
                    syscall_entry_syms: syscall_entry_syms.clone(),
                    preempt_handler_syms: preempt_handler_syms.clone(),
                    baremetal_arch: baremetal,
                    const_scalars: const_scalars.clone(),
                    const_arrays: const_arrays.clone(),
                    unsigned_vars: const_unsigned.clone(),
                    unsigned_fns: unsigned_fns.clone(),
                    unsigned_struct_fields: unsigned_struct_fields.clone(),
                    string_pool: global_string_pool.clone(),
                    ..Default::default()
                };

                let is_hosted_main = baremetal.is_none() && f.name == "main";
                let fn_sym = if f.is_kernel_entry() || f.is_panic_handler() {
                    f.name.clone()
                } else if is_hosted_main {
                    "main".to_string()
                } else {
                    format!("{}_{}", mod_name, f.name)
                };

                let ret_ll = if is_hosted_main && f.return_type.is_none() {
                    Some("i32".to_string())
                } else {
                    f.return_type.as_ref().map(Self::map_llvm_type)
                };
                let ret_sig = ret_ll.clone().unwrap_or_else(|| "void".to_string());

                let mut param_sigs = Vec::new();
                if !is_hosted_main {
                    for p in &f.params {
                        if Self::is_unsigned_type_expr(&p.ty) {
                            ctx.unsigned_vars.insert(p.name.clone());
                        }
                        let p_ty = Self::map_param_llvm_type(p);
                        let p_reg = format!("%arg_{}", p.name);
                        if let Some(cap) = &p.capability {
                            match (&cap.kind, &cap.generic_arg) {
                                (CapabilityKind::MutColumn, Some(CapGenericArg::TypeName(t)))
                                | (CapabilityKind::ReadColumn, Some(CapGenericArg::TypeName(t))) => {
                                    ctx.soa_columns.insert(p.name.clone(), t.clone());
                                    param_sigs.push(format!(
                                        "ptr noalias nocapture noundef align 64 {}",
                                        p_reg
                                    ));
                                }
                                (CapabilityKind::MutSlice, _) | (CapabilityKind::ReadSlice, _) => {
                                    let elem_ll = cap
                                        .slice_element_type()
                                        .map(|et| Self::map_llvm_type(&et))
                                        .unwrap_or_else(|| "i8".to_string());
                                    ctx.slice_elems.insert(p.name.clone(), elem_ll);
                                    param_sigs.push(format!("%rts_slice_t {}", p_reg));
                                }
                                _ => {
                                    ctx.hw_caps.insert(p.name.clone(), cap.kind.clone());
                                    if let Some(CapGenericArg::HardwareAddress(addr)) =
                                        cap.generic_arg
                                    {
                                        ctx.hw_cap_addrs.insert(p.name.clone(), addr);
                                    }
                                    param_sigs.push(format!("ptr noalias noundef {}", p_reg));
                                }
                            }
                        } else if p.is_inout {
                            ctx.inout_params.insert(p.name.clone());
                            let inner_ll = Self::map_llvm_type(&p.ty);
                            ctx.var_ptrs
                                .insert(p.name.clone(), (p_reg.clone(), inner_ll));
                            param_sigs.push(format!("ptr noalias noundef {}", p_reg));
                        } else {
                            param_sigs.push(format!("{} {}", p_ty, p_reg));
                        }
                        ctx.param_vals
                            .insert(p.name.clone(), (p_reg, p_ty));
                        if let TypeExpr::Named { name, .. } = &p.ty {
                            ctx.local_struct_names.insert(p.name.clone(), name.clone());
                        }
                    }
                }

                let mut fn_attrs_suffix = String::new();
                if let Some(sec) = f.link_section() {
                    fn_attrs_suffix.push_str(&format!(" section \"{}\"", sec));
                }
                if let Some(align_b) = f.align_bytes() {
                    if align_b > 0 {
                        fn_attrs_suffix.push_str(&format!(" align {}", align_b));
                    }
                }

                functions_ir.push_str(&format!(
                    "define dso_local {} @{}({}) #0{} {{\nentry:\n",
                    ret_sig,
                    fn_sym,
                    param_sigs.join(", "),
                    fn_attrs_suffix
                ));

                let mut body_ir = String::new();

                // Promove parÃƒÂ¢metros escalares/structs para stack slots (`alloca`) no bloco entry
                if is_hosted_main {
                    for p in &f.params {
                        if let Some(cap) = &p.capability {
                            if matches!(cap.kind, CapabilityKind::ScopedArena(ArenaScope::Static)) {
                                ctx.hw_caps.insert(p.name.clone(), cap.kind.clone());
                                ctx.param_vals.insert(
                                    p.name.clone(),
                                    ("@__rts_static_arena_hdr".to_string(), "ptr".to_string()),
                                );
                                continue;
                            }
                            let hal_ty = Self::hal_cap_llvm_struct_ty(&cap.kind);
                            let slot = format!("%cap_{}", p.name);
                            ctx.entry_allocas.push_str(&format!("  {} = alloca {}, align 8\n", slot, hal_ty));
                            body_ir.push_str(&format!(
                                "  store {} zeroinitializer, ptr {}, align 8\n",
                                hal_ty, slot
                            ));
                            if matches!(cap.kind, CapabilityKind::ScopedArena(_)) {
                                let cap_p = ctx.next_reg();
                                body_ir.push_str(&format!(
                                    "  {} = getelementptr inbounds %rts_arena_t, ptr {}, i32 0, i32 1\n",
                                    cap_p, slot
                                ));
                                body_ir.push_str(&format!("  store i64 65536, ptr {}, align 8\n", cap_p));
                            }
                            ctx.hw_caps.insert(p.name.clone(), cap.kind.clone());
                            ctx.param_vals.insert(p.name.clone(), (slot, "ptr".to_string()));
                        }
                    }
                } else {
                    for p in &f.params {
                        if matches!(
                            p.capability.as_ref().map(|c| &c.kind),
                            Some(CapabilityKind::ScopedArena(ArenaScope::Static))
                        ) {
                            ctx.param_vals.insert(
                                p.name.clone(),
                                ("@__rts_static_arena_hdr".to_string(), "ptr".to_string()),
                            );
                        }
                        if !p.is_cap && !p.is_inout {
                            let p_ty = Self::map_param_llvm_type(p);
                            let p_align = Self::llvm_align_for_ty(&p_ty);
                            let slot = format!("%slot_{}", p.name);
                            ctx.entry_allocas.push_str(&format!("  {} = alloca {}, align 8\n", slot, p_ty));
                            body_ir.push_str(&format!(
                                "  store {} %arg_{}, ptr {}, align {}\n",
                                p_ty, p.name, slot, p_align
                            ));
                            ctx.var_ptrs.insert(p.name.clone(), (slot, p_ty));
                        }
                    }
                }

                for stmt in &f.body {
                    if ctx.block_terminated {
                        break;
                    }
                    Self::lower_stmt(&mut body_ir, stmt, &mut ctx, &ret_ll);
                }

                if !ctx.block_terminated {
                    match &ret_ll {
                        Some(r) if r == "float" || r == "double" => {
                            body_ir.push_str(&format!("  ret {} 0.0\n", r));
                        }
                        Some(r) if r.starts_with('%') || r.starts_with('{') => {
                            body_ir.push_str(&format!("  ret {} zeroinitializer\n", r));
                        }
                        Some(r) => {
                            body_ir.push_str(&format!("  ret {} 0\n", r));
                        }
                        None => {
                            body_ir.push_str("  ret void\n");
                        }
                    }
                }

                functions_ir.push_str(&ctx.entry_allocas);
                functions_ir.push_str(&body_ir);
                functions_ir.push_str("}\n\n");

                if baremetal.is_some() && f.is_interrupt_handler() {
                    Self::emit_baremetal_isr_trampoline(
                        &mut functions_ir,
                        f,
                        &fn_sym,
                        &mod_name,
                        baremetal.unwrap(),
                    );
                }

                if baremetal.is_some() && task_entry_syms.contains_key(&f.name) {
                    Self::emit_baremetal_task_trampoline(
                        &mut functions_ir,
                        f,
                        &fn_sym,
                        &mod_name,
                        baremetal.unwrap(),
                    );
                }

                if baremetal.is_some() && syscall_entry_syms.contains_key(&f.name) {
                    Self::emit_baremetal_syscall_trampoline(
                        &mut functions_ir,
                        f,
                        &fn_sym,
                        &mod_name,
                    );
                }

                if baremetal.is_some() && preempt_handler_syms.contains_key(&f.name) {
                    Self::emit_baremetal_preempt_trampoline(
                        &mut functions_ir,
                        f,
                        &fn_sym,
                        &mod_name,
                        baremetal.unwrap(),
                    );
                }

                if let Some(arch) = baremetal {
                    if arch == BaremetalArch::UserspaceX86_64 && f.name == "main" {
                        Self::emit_userspace_entry(&mut functions_ir, f, &fn_sym);
                    } else if f.is_kernel_entry() && arch != BaremetalArch::UserspaceX86_64 {
                        Self::emit_baremetal_limine_entry(
                            &mut functions_ir,
                            f,
                            &fn_sym,
                            &struct_field_indices,
                            arch,
                        );
                    }
                }

                global_string_pool = ctx.string_pool;
            }
        }

        // 4. EmissÃƒÂ£o da Tabela de Strings Constantes (`@.str.*`)
        if baremetal.is_none() || !global_string_pool.is_empty() {
            out.push_str("; --- Constant UTF-8 String Pool ---\n");
            for (glob, content, byte_len) in &global_string_pool {
                if baremetal.is_some()
                    && matches!(
                        glob.as_str(),
                        "@.str.fmt_ln" | "@.str.fmt_f32" | "@.str.fmt_i32" | "@.str.fmt_u32"
                    )
                {
                    continue;
                }
                let escaped = Self::escape_llvm_string(content);
                out.push_str(&format!(
                    "{} = private unnamed_addr constant [{} x i8] c\"{}\\00\", align 1\n",
                    glob, byte_len, escaped
                ));
            }
            out.push('\n');
        }

        out.push_str(&functions_ir);

        match baremetal {
            None => {
                out.push_str("attributes #0 = { nounwind uwtable \"frame-pointer\"=\"none\" \"target-cpu\"=\"x86-64-v3\" }\n\n");
                out.push_str("!0 = distinct !{!0, !1, !2}\n");
                out.push_str("!1 = !{!\"llvm.loop.vectorize.enable\", i1 true}\n");
                out.push_str("!2 = !{!\"llvm.loop.vectorize.width\", i32 8}\n");
            }
            Some(BaremetalArch::X86_64) => {
                out.push_str("attributes #0 = { nounwind nobuiltin noredzone \"frame-pointer\"=\"none\" \"no-builtins\" \"target-features\"=\"-mmx,-sse,-sse2,-sse3,-ssse3,-sse4.1,-sse4.2,-avx,-avx2\" }\n");
                out.push_str("attributes #1 = { naked noinline nounwind nobuiltin noredzone \"no-builtins\" \"target-features\"=\"-mmx,-sse,-sse2,-sse3,-ssse3,-sse4.1,-sse4.2,-avx,-avx2\" }\n\n");
                out.push_str("!0 = distinct !{!0, !1}\n");
                out.push_str("!1 = !{!\"llvm.loop.vectorize.enable\", i1 false}\n");
                out.push_str("!llvm.module.flags = !{!3}\n");
                out.push_str("!3 = !{i32 1, !\"Code Model\", i32 4}\n");
            }
            Some(BaremetalArch::Aarch64) => {
                out.push_str("attributes #0 = { nounwind nobuiltin \"frame-pointer\"=\"none\" \"no-builtins\" }\n");
                out.push_str("attributes #1 = { noinline nounwind nobuiltin \"no-builtins\" }\n\n");
                out.push_str("!0 = distinct !{!0, !1}\n");
                out.push_str("!1 = !{!\"llvm.loop.vectorize.enable\", i1 false}\n");
            }
            Some(BaremetalArch::UserspaceX86_64) => {
                out.push_str("attributes #0 = { nounwind nobuiltin noredzone \"frame-pointer\"=\"none\" \"no-builtins\" \"target-features\"=\"-mmx,-sse,-sse2,-sse3,-ssse3,-sse4.1,-sse4.2,-avx,-avx2\" }\n");
                out.push_str("attributes #1 = { naked noinline nounwind nobuiltin noredzone \"no-builtins\" \"target-features\"=\"-mmx,-sse,-sse2,-sse3,-ssse3,-sse4.1,-sse4.2,-avx,-avx2\" }\n\n");
                out.push_str("!0 = distinct !{!0, !1}\n");
                out.push_str("!1 = !{!\"llvm.loop.vectorize.enable\", i1 false}\n");
            }
        }

        out
    }

    fn lower_stmt(
        out: &mut String,
        stmt: &Stmt,
        ctx: &mut LlvmLoweringCtx,
        fn_ret: &Option<String>,
    ) {
        match stmt {
            Stmt::Let {
                name, ty, value, ..
            } => {
                let inferred_cap = if ty.is_none() {
                    if let Expr::StaticCall {
                        namespace, func: cf, ..
                    } = value
                    {
                        if cf == "new"
                            && matches!(
                                namespace.as_str(),
                                "WindowHost"
                                    | "InputDevice"
                                    | "FileSystem"
                                    | "AudioDevice"
                                    | "AudioInput"
                                    | "NetworkSocket"
                                    | "NetSocket"
                                    | "StaticArena"
                                    | "FrameArena"
                                    | "LevelArena"
                                    | "MonotonicClock"
                            )
                        {
                            Some(CapabilitySpec::from_name_and_arg(namespace, None))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(cap_spec) = match ty {
                    Some(TypeExpr::Capability(c)) => Some(c.clone()),
                    _ => inferred_cap,
                } {
                    let cap_spec = &cap_spec;
                    if matches!(
                        cap_spec.kind,
                        CapabilityKind::MutColumn | CapabilityKind::ReadColumn
                    ) {
                        if let Some(CapGenericArg::TypeName(comp_name)) = &cap_spec.generic_arg {
                            ctx.soa_columns.insert(name.clone(), comp_name.clone());
                            if let Expr::MethodCall { method, args, .. } = value {
                                if method == "alloc_column" && args.len() == 1 {
                                    let (cnt_v, cnt_t) =
                                        Self::lower_expr(out, &args[0], ctx, Some("i64"));
                                    let cnt_64 = Self::ensure_i64(out, ctx, &cnt_v, &cnt_t);
                                    let hdr_sz_ptr = ctx.next_reg();
                                    let hdr_sz = ctx.next_reg();
                                    out.push_str(&format!(
                                        "  {} = getelementptr %{}_soa_column_t, ptr null, i32 1\n",
                                        hdr_sz_ptr, comp_name
                                    ));
                                    out.push_str(&format!(
                                        "  {} = ptrtoint ptr {} to i64\n",
                                        hdr_sz, hdr_sz_ptr
                                    ));
                                    let col_ptr = ctx.next_reg();
                                    out.push_str(&format!(
                                        "  {} = call ptr @__rts_static_arena_alloc(i64 1, i64 {})\n",
                                        col_ptr, hdr_sz
                                    ));
                                    let lanes = ctx
                                        .component_soa_lanes
                                        .get(comp_name)
                                        .cloned()
                                        .unwrap_or_default();
                                    for (lane_idx, lane_ll) in &lanes {
                                        let esz_p = ctx.next_reg();
                                        let esz = ctx.next_reg();
                                        out.push_str(&format!(
                                            "  {} = getelementptr {}, ptr null, i32 1\n",
                                            esz_p, lane_ll
                                        ));
                                        out.push_str(&format!(
                                            "  {} = ptrtoint ptr {} to i64\n",
                                            esz, esz_p
                                        ));
                                        let lptr = ctx.next_reg();
                                        out.push_str(&format!(
                                            "  {} = call ptr @__rts_static_arena_alloc(i64 {}, i64 {})\n",
                                            lptr, cnt_64, esz
                                        ));
                                        let lgep = ctx.next_reg();
                                        out.push_str(&format!(
                                            "  {} = getelementptr inbounds %{}_soa_column_t, ptr {}, i32 0, i32 {}\n",
                                            lgep, comp_name, col_ptr, lane_idx
                                        ));
                                        out.push_str(&format!(
                                            "  store ptr {}, ptr {}, align 8\n",
                                            lptr, lgep
                                        ));
                                    }
                                    let cnt_idx = lanes.len() + 1;
                                    let cap_idx = lanes.len() + 2;
                                    let cgep = ctx.next_reg();
                                    out.push_str(&format!(
                                        "  {} = getelementptr inbounds %{}_soa_column_t, ptr {}, i32 0, i32 {}\n",
                                        cgep, comp_name, col_ptr, cnt_idx
                                    ));
                                    out.push_str(&format!("  store i64 {}, ptr {}, align 8\n", cnt_64, cgep));
                                    let kgep = ctx.next_reg();
                                    out.push_str(&format!(
                                        "  {} = getelementptr inbounds %{}_soa_column_t, ptr {}, i32 0, i32 {}\n",
                                        kgep, comp_name, col_ptr, cap_idx
                                    ));
                                    out.push_str(&format!("  store i64 {}, ptr {}, align 8\n", cnt_64, kgep));
                                    if ctx.baremetal_arch.is_some() {
                                        out.push_str(&format!(
                                            "  store ptr {}, ptr @__rts_global_soa_col_{}, align 8\n",
                                            col_ptr, comp_name
                                        ));
                                    }
                                    ctx.param_vals
                                        .insert(name.clone(), (col_ptr, "ptr".to_string()));
                                    return;
                                }
                            }
                        }
                        let (val_v, _) = Self::lower_expr(out, value, ctx, Some("ptr"));
                        ctx.param_vals
                            .insert(name.clone(), (val_v, "ptr".to_string()));
                        return;
                    }
                    if matches!(
                        cap_spec.kind,
                        CapabilityKind::MutSlice | CapabilityKind::ReadSlice
                    ) {
                        let elem_ll = cap_spec
                            .slice_element_type()
                            .map(|et| Self::map_llvm_type(&et))
                            .unwrap_or_else(|| "i8".to_string());
                        ctx.slice_elems.insert(name.clone(), elem_ll.clone());
                        if let Some(elem_te) = cap_spec.slice_element_type() {
                            if Self::is_unsigned_type_expr(&elem_te) {
                                ctx.unsigned_vars.insert(name.clone());
                            }
                        }
                        if let Expr::MethodCall { method, args, .. } = value {
                            if method == "alloc_slice" && args.len() == 1 {
                                let (cnt_v, cnt_t) =
                                    Self::lower_expr(out, &args[0], ctx, Some("i64"));
                                let cnt_64 = Self::ensure_i64(out, ctx, &cnt_v, &cnt_t);
                                let sz_ptr = ctx.next_reg();
                                let sz_val = ctx.next_reg();
                                out.push_str(&format!(
                                    "  {} = getelementptr {}, ptr null, i32 1\n",
                                    sz_ptr, elem_ll
                                ));
                                out.push_str(&format!(
                                    "  {} = ptrtoint ptr {} to i64\n",
                                    sz_val, sz_ptr
                                ));
                                let raw_ptr = ctx.next_reg();
                                out.push_str(&format!(
                                    "  {} = call ptr @__rts_static_arena_alloc(i64 {}, i64 {})\n",
                                    raw_ptr, cnt_64, sz_val
                                ));
                                let s0 = ctx.next_reg();
                                out.push_str(&format!(
                                    "  {} = insertvalue %rts_slice_t zeroinitializer, ptr {}, 0\n",
                                    s0, raw_ptr
                                ));
                                let s1 = ctx.next_reg();
                                out.push_str(&format!(
                                    "  {} = insertvalue %rts_slice_t {}, i64 {}, 1\n",
                                    s1, s0, cnt_64
                                ));
                                ctx.param_vals
                                    .insert(name.clone(), (s1, "%rts_slice_t".to_string()));
                                return;
                            }
                        }
                        let (val_v, _) = Self::lower_expr(out, value, ctx, Some("%rts_slice_t"));
                        ctx.param_vals
                            .insert(name.clone(), (val_v, "%rts_slice_t".to_string()));
                        return;
                    }
                    if matches!(cap_spec.kind, CapabilityKind::ScopedArena(ArenaScope::Static)) {
                        ctx.hw_caps.insert(name.clone(), cap_spec.kind.clone());
                        ctx.param_vals.insert(
                            name.clone(),
                            ("@__rts_static_arena_hdr".to_string(), "ptr".to_string()),
                        );
                        return;
                    }
                    let hal_ty = Self::hal_cap_llvm_struct_ty(&cap_spec.kind);
                    let slot = format!("%cap_{}_{}", name, ctx.next_label_id());
                    ctx.entry_allocas.push_str(&format!("  {} = alloca {}, align 8\n", slot, hal_ty));
                    out.push_str(&format!(
                        "  store {} zeroinitializer, ptr {}, align 8\n",
                        hal_ty, slot
                    ));
                    if matches!(cap_spec.kind, CapabilityKind::ScopedArena(_)) {
                        let cap_p = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = getelementptr inbounds %rts_arena_t, ptr {}, i32 0, i32 1\n",
                            cap_p, slot
                        ));
                        out.push_str(&format!("  store i64 65536, ptr {}, align 8\n", cap_p));
                    }
                    ctx.hw_caps.insert(name.clone(), cap_spec.kind.clone());
                    ctx.param_vals
                        .insert(name.clone(), (slot, "ptr".to_string()));
                    return;
                }

                if let Some(TypeExpr::Named { name: s_name, .. }) = ty {
                    ctx.local_struct_names.insert(name.clone(), s_name.clone());
                } else if let Expr::StructInit { struct_name, .. } = value {
                    ctx.local_struct_names
                        .insert(name.clone(), struct_name.clone());
                }

                // Array literal `let pesos = [1.0, 2.0, 3.0, 4.0];`
                if let Expr::ArrayLit { elements, .. } = value {
                    let elem_ty = match ty {
                        Some(TypeExpr::Array(inner, _)) => Self::map_llvm_type(inner),
                        _ => "float".to_string(),
                    };
                    let arr_ty = format!("[{} x {}]", elements.len(), elem_ty);
                    let slot = ctx.next_reg();
                    ctx.entry_allocas.push_str(&format!("  {} = alloca {}, align 16\n", slot, arr_ty));
                    for (idx, el) in elements.iter().enumerate() {
                        let (el_v, _) = Self::lower_expr(out, el, ctx, Some(&elem_ty));
                        let gep = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = getelementptr inbounds {}, ptr {}, i64 0, i64 {}\n",
                            gep, arr_ty, slot, idx
                        ));
                        out.push_str(&format!(
                            "  store {} {}, ptr {}, align 4\n",
                            elem_ty, el_v, gep
                        ));
                    }
                    ctx.var_ptrs.insert(name.clone(), (slot, arr_ty));
                    return;
                }

                if let Some(t_expr) = ty {
                    if Self::is_unsigned_type_expr(t_expr) {
                        ctx.unsigned_vars.insert(name.clone());
                    }
                } else if Self::is_expr_unsigned(value, ctx) {
                    ctx.unsigned_vars.insert(name.clone());
                }

                let explicit_ty = ty.as_ref().map(Self::map_llvm_type);
                let (val_reg, val_ty) =
                    Self::lower_expr(out, value, ctx, explicit_ty.as_deref());
                let final_ty = explicit_ty.unwrap_or_else(|| val_ty.clone());
                let coerced_reg = Self::coerce_scalar(out, ctx, &val_reg, &val_ty, &final_ty);

                let align = Self::llvm_align_for_ty(&final_ty);
                let slot = ctx.next_reg();
                ctx.entry_allocas.push_str(&format!("  {} = alloca {}, align 8\n", slot, final_ty));
                out.push_str(&format!(
                    "  store {} {}, ptr {}, align {}\n",
                    final_ty, coerced_reg, slot, align
                ));
                ctx.var_ptrs.insert(name.clone(), (slot, final_ty));
            }

            Stmt::Assign { target, value, .. } => {
                // Caso 1: Escrita em coluna SoA `pos[i].py = ny;`
                if let Expr::FieldAccess {
                    receiver, field, ..
                } = target
                {
                    if let Expr::Index {
                        receiver: col_expr,
                        index,
                        ..
                    } = receiver.as_ref()
                    {
                        if let Expr::Ident(col_name, _) = col_expr.as_ref() {
                            if let Some(comp_name) = ctx.soa_columns.get(col_name).cloned() {
                                let field_idx = ctx
                                    .component_soa_fields
                                    .get(&(comp_name.clone(), field.clone()))
                                    .copied()
                                    .unwrap_or(0);
                                let field_ty = ctx
                                    .component_soa_field_types
                                    .get(&(comp_name.clone(), field.clone()))
                                    .cloned()
                                    .unwrap_or_else(|| "float".to_string());
                                let field_align = Self::llvm_align_for_ty(&field_ty);
                                let col_reg = ctx
                                    .param_vals
                                    .get(col_name)
                                    .map(|(r, _)| r.clone())
                                    .unwrap_or_else(|| format!("%arg_{}", col_name));
                                let (idx_v, idx_t) =
                                    Self::lower_expr(out, index, ctx, Some("i64"));
                                let idx_64 = Self::ensure_i64(out, ctx, &idx_v, &idx_t);
                                let (val_v, val_t) =
                                    Self::lower_expr(out, value, ctx, Some(&field_ty));
                                let coerced =
                                    Self::coerce_scalar(out, ctx, &val_v, &val_t, &field_ty);

                                let field_ptr_gep = ctx.next_reg();
                                out.push_str(&format!(
                                    "  {} = getelementptr inbounds %{}_soa_column_t, ptr {}, i32 0, i32 {}\n",
                                    field_ptr_gep, comp_name, col_reg, field_idx
                                ));
                                let base_ptr = ctx.next_reg();
                                out.push_str(&format!(
                                    "  {} = load ptr, ptr {}, align 8\n",
                                    base_ptr, field_ptr_gep
                                ));
                                let elem_gep = ctx.next_reg();
                                out.push_str(&format!(
                                    "  {} = getelementptr inbounds {}, ptr {}, i64 {}\n",
                                    elem_gep, field_ty, base_ptr, idx_64
                                ));
                                out.push_str(&format!(
                                    "  store {} {}, ptr {}, align {}\n",
                                    field_ty, coerced, elem_gep, field_align
                                ));
                                return;
                            }
                        }
                    }

                    // Caso 1b: Escrita em campo de struct local, aninhada ou `inout` (`stalker.hp = ...`, `slice[i].field = ...`, `view.slice[i].field = ...`)
                    if let Some((rec_ptr, rec_ty)) = Self::lower_lvalue_ptr(out, receiver, ctx) {
                        if rec_ty.starts_with('%') && rec_ty.ends_with("_t") {
                            let s_name = &rec_ty[1..rec_ty.len() - 2];
                            if let Some((f_idx, f_ty)) = ctx
                                .struct_field_indices
                                .get(&(s_name.to_string(), field.clone()))
                                .cloned()
                            {
                                let (val_v, val_t) =
                                    Self::lower_expr(out, value, ctx, Some(&f_ty));
                                let coerced =
                                    Self::coerce_scalar(out, ctx, &val_v, &val_t, &f_ty);
                                let f_align = Self::llvm_align_for_ty(&f_ty);
                                let gep = ctx.next_reg();
                                out.push_str(&format!(
                                    "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 {}\n",
                                    gep, rec_ty, rec_ptr, f_idx
                                ));
                                out.push_str(&format!(
                                    "  store {} {}, ptr {}, align {}\n",
                                    f_ty, coerced, gep, f_align
                                ));
                                return;
                            }
                        }
                    }
                }

                // Caso 1c: Escrita em `MutSlice<T>`, `@view` slice field, ou array local (`fb[idx] = color;`, `view.pos_x[i] = x;`)
                if let Expr::Index {
                    receiver, index, ..
                } = target
                {
                    if let Some((slice_val, elem_ty)) =
                        Self::resolve_slice_value_and_elem(out, receiver, ctx)
                    {
                        let data_ptr = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = extractvalue %rts_slice_t {}, 0\n",
                            data_ptr, slice_val
                        ));
                        let (idx_v, idx_t) = Self::lower_expr(out, index, ctx, Some("i64"));
                        let idx_64 = Self::ensure_i64(out, ctx, &idx_v, &idx_t);
                        let (val_v, val_t) = Self::lower_expr(out, value, ctx, Some(&elem_ty));
                        let coerced = Self::coerce_scalar(out, ctx, &val_v, &val_t, &elem_ty);
                        let el_align = Self::llvm_align_for_ty(&elem_ty);
                        let gep = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = getelementptr inbounds {}, ptr {}, i64 {}\n",
                            gep, elem_ty, data_ptr, idx_64
                        ));
                        out.push_str(&format!(
                            "  store {} {}, ptr {}, align {}\n",
                            elem_ty, coerced, gep, el_align
                        ));
                        return;
                    }
                    if let Expr::Ident(col_name, _) = receiver.as_ref() {
                        if let Some(comp_name) = ctx.soa_columns.get(col_name).cloned() {
                            if let Expr::StructInit { fields, .. } = value {
                                let col_reg = ctx
                                    .param_vals
                                    .get(col_name)
                                    .map(|(r, _)| r.clone())
                                    .unwrap_or_else(|| format!("%arg_{}", col_name));
                                let (idx_v, idx_t) =
                                    Self::lower_expr(out, index, ctx, Some("i64"));
                                let idx_64 = Self::ensure_i64(out, ctx, &idx_v, &idx_t);
                                for (fname, fexpr) in fields {
                                    if let Some(field_idx) = ctx
                                        .component_soa_fields
                                        .get(&(comp_name.clone(), fname.clone()))
                                        .copied()
                                    {
                                        let field_ty = ctx
                                            .component_soa_field_types
                                            .get(&(comp_name.clone(), fname.clone()))
                                            .cloned()
                                            .unwrap_or_else(|| "float".to_string());
                                        let field_align = Self::llvm_align_for_ty(&field_ty);
                                        let (val_v, val_t) =
                                            Self::lower_expr(out, fexpr, ctx, Some(&field_ty));
                                        let coerced = Self::coerce_scalar(
                                            out, ctx, &val_v, &val_t, &field_ty,
                                        );
                                        let field_ptr_gep = ctx.next_reg();
                                        out.push_str(&format!(
                                            "  {} = getelementptr inbounds %{}_soa_column_t, ptr {}, i32 0, i32 {}\n",
                                            field_ptr_gep, comp_name, col_reg, field_idx
                                        ));
                                        let base_ptr = ctx.next_reg();
                                        out.push_str(&format!(
                                            "  {} = load ptr, ptr {}, align 8\n",
                                            base_ptr, field_ptr_gep
                                        ));
                                        let elem_gep = ctx.next_reg();
                                        out.push_str(&format!(
                                            "  {} = getelementptr inbounds {}, ptr {}, i64 {}\n",
                                            elem_gep, field_ty, base_ptr, idx_64
                                        ));
                                        out.push_str(&format!(
                                            "  store {} {}, ptr {}, align {}\n",
                                            field_ty, coerced, elem_gep, field_align
                                        ));
                                    }
                                }
                                return;
                            }
                        }
                    }
                    if let Expr::Ident(arr_name, _) = receiver.as_ref() {
                        if let Some((slot, arr_ty)) = ctx.var_ptrs.get(arr_name).cloned() {
                            if arr_ty.starts_with('[') {
                                let elem_ty = arr_ty
                                    .split(" x ")
                                    .nth(1)
                                    .map(|s| s.trim_end_matches(']').to_string())
                                    .unwrap_or_else(|| "i32".to_string());
                                let (idx_v, idx_t) = Self::lower_expr(out, index, ctx, Some("i64"));
                                let idx_64 = Self::ensure_i64(out, ctx, &idx_v, &idx_t);
                                let (val_v, val_t) =
                                    Self::lower_expr(out, value, ctx, Some(&elem_ty));
                                let coerced =
                                    Self::coerce_scalar(out, ctx, &val_v, &val_t, &elem_ty);
                                let gep = ctx.next_reg();
                                out.push_str(&format!(
                                    "  {} = getelementptr inbounds {}, ptr {}, i64 0, i64 {}\n",
                                    gep, arr_ty, slot, idx_64
                                ));
                                out.push_str(&format!(
                                    "  store {} {}, ptr {}, align 4\n",
                                    elem_ty, coerced, gep
                                ));
                                return;
                            }
                        }
                    }
                }

                // Caso 2: VariÃƒÂ¡vel local mutÃƒÂ¡vel (ou parÃƒÂ¢metro `inout` escalar)
                if let Expr::Ident(var_name, _) = target {
                    if let Some((slot, var_ty)) = ctx.var_ptrs.get(var_name).cloned() {
                        let (val_v, val_t) = Self::lower_expr(out, value, ctx, Some(&var_ty));
                        let coerced = Self::coerce_scalar(out, ctx, &val_v, &val_t, &var_ty);
                        out.push_str(&format!(
                            "  store {} {}, ptr {}, align 4\n",
                            var_ty, coerced, slot
                        ));
                    }
                }
            }

            Stmt::If {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                let (cond_v, cond_t) = Self::lower_expr(out, condition, ctx, Some("i1"));
                let cond_i1 = Self::ensure_i1(out, ctx, &cond_v, &cond_t);
                let id = ctx.next_label_id();
                let then_lbl = format!("if.then.{}", id);
                let else_lbl = format!("if.else.{}", id);
                let end_lbl = format!("if.end.{}", id);

                if else_branch.is_some() {
                    out.push_str(&format!(
                        "  br i1 {}, label %{}, label %{}\n",
                        cond_i1, then_lbl, else_lbl
                    ));
                } else {
                    out.push_str(&format!(
                        "  br i1 {}, label %{}, label %{}\n",
                        cond_i1, then_lbl, end_lbl
                    ));
                }

                out.push_str(&format!("{}:\n", then_lbl));
                ctx.block_terminated = false;
                for s in then_branch {
                    if ctx.block_terminated {
                        break;
                    }
                    Self::lower_stmt(out, s, ctx, fn_ret);
                }
                let then_terminated = ctx.block_terminated;
                if !then_terminated {
                    out.push_str(&format!("  br label %{}\n", end_lbl));
                }

                if let Some(eb) = else_branch {
                    out.push_str(&format!("{}:\n", else_lbl));
                    ctx.block_terminated = false;
                    for s in eb {
                        if ctx.block_terminated {
                            break;
                        }
                        Self::lower_stmt(out, s, ctx, fn_ret);
                    }
                    let else_terminated = ctx.block_terminated;
                    if !else_terminated {
                        out.push_str(&format!("  br label %{}\n", end_lbl));
                    }
                }

                out.push_str(&format!("{}:\n", end_lbl));
                ctx.block_terminated = false;
            }

            Stmt::While {
                condition, body, ..
            } => {
                let id = ctx.next_label_id();
                let cond_lbl = format!("while.cond.{}", id);
                let body_lbl = format!("while.body.{}", id);
                let end_lbl = format!("while.end.{}", id);

                out.push_str(&format!("  br label %{}\n", cond_lbl));
                out.push_str(&format!("{}:\n", cond_lbl));
                ctx.block_terminated = false;
                let (cond_v, cond_t) = Self::lower_expr(out, condition, ctx, Some("i1"));
                let cond_i1 = Self::ensure_i1(out, ctx, &cond_v, &cond_t);
                out.push_str(&format!(
                    "  br i1 {}, label %{}, label %{}\n",
                    cond_i1, body_lbl, end_lbl
                ));

                out.push_str(&format!("{}:\n", body_lbl));
                ctx.block_terminated = false;
                ctx.loop_exit_stack
                    .push((cond_lbl.clone(), end_lbl.clone()));
                for s in body {
                    if ctx.block_terminated {
                        break;
                    }
                    Self::lower_stmt(out, s, ctx, fn_ret);
                }
                ctx.loop_exit_stack.pop();
                if !ctx.block_terminated {
                    out.push_str(&format!("  br label %{}\n", cond_lbl));
                }

                out.push_str(&format!("{}:\n", end_lbl));
                ctx.block_terminated = false;
            }

            Stmt::ForRange {
                iterator,
                start,
                end,
                body,
                ..
            } => {
                let (s_v, s_t) = Self::lower_expr(out, start, ctx, Some("i64"));
                let s_64 = Self::ensure_i64(out, ctx, &s_v, &s_t);
                let (e_v, e_t) = Self::lower_expr(out, end, ctx, Some("i64"));
                let e_64 = Self::ensure_i64(out, ctx, &e_v, &e_t);

                let iter_slot = ctx.next_reg();
                ctx.entry_allocas.push_str(&format!("  {} = alloca i64, align 8\n", iter_slot));
                out.push_str(&format!("  store i64 {}, ptr {}, align 8\n", s_64, iter_slot));
                ctx.var_ptrs
                    .insert(iterator.clone(), (iter_slot.clone(), "i64".to_string()));

                let id = ctx.next_label_id();
                let cond_lbl = format!("for.cond.{}", id);
                let body_lbl = format!("for.body.{}", id);
                let inc_lbl = format!("for.inc.{}", id);
                let end_lbl = format!("for.end.{}", id);

                out.push_str(&format!("  br label %{}\n", cond_lbl));
                out.push_str(&format!("{}:\n", cond_lbl));
                let cur_i = ctx.next_reg();
                out.push_str(&format!("  {} = load i64, ptr {}, align 8\n", cur_i, iter_slot));
                let cmp_r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = icmp ult i64 {}, {}\n",
                    cmp_r, cur_i, e_64
                ));
                out.push_str(&format!(
                    "  br i1 {}, label %{}, label %{}\n",
                    cmp_r, body_lbl, end_lbl
                ));

                out.push_str(&format!("{}:\n", body_lbl));
                ctx.block_terminated = false;
                ctx.loop_exit_stack.push((inc_lbl.clone(), end_lbl.clone()));
                for s in body {
                    if ctx.block_terminated {
                        break;
                    }
                    Self::lower_stmt(out, s, ctx, fn_ret);
                }
                ctx.loop_exit_stack.pop();
                if !ctx.block_terminated {
                    out.push_str(&format!("  br label %{}\n", inc_lbl));
                }

                out.push_str(&format!("{}:\n", inc_lbl));
                let prev_i = ctx.next_reg();
                out.push_str(&format!("  {} = load i64, ptr {}, align 8\n", prev_i, iter_slot));
                let next_i = ctx.next_reg();
                out.push_str(&format!("  {} = add i64 {}, 1\n", next_i, prev_i));
                out.push_str(&format!(
                    "  store i64 {}, ptr {}, align 8\n",
                    next_i, iter_slot
                ));
                out.push_str(&format!("  br label %{}, !llvm.loop !0\n", cond_lbl));

                out.push_str(&format!("{}:\n", end_lbl));
                ctx.block_terminated = false;
            }

            Stmt::Break { .. } => {
                if let Some((_, end_lbl)) = ctx.loop_exit_stack.last() {
                    out.push_str(&format!("  br label %{}\n", end_lbl));
                    ctx.block_terminated = true;
                }
            }

            Stmt::Continue { .. } => {
                if let Some((step_lbl, _)) = ctx.loop_exit_stack.last() {
                    out.push_str(&format!("  br label %{}\n", step_lbl));
                    ctx.block_terminated = true;
                }
            }

            Stmt::Match { expr, arms, .. } => {
                let (scrut_v, scrut_t) = Self::lower_expr(out, expr, ctx, None);
                if scrut_t.starts_with("{ i1, ") && arms.len() >= 2 {
                    let inner_ty = scrut_t
                        .trim_start_matches("{ i1, ")
                        .trim_end_matches(" }")
                        .to_string();
                    let tag_reg = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = extractvalue {} {}, 0\n",
                        tag_reg, scrut_t, scrut_v
                    ));
                    let id = ctx.next_label_id();
                    let ok_lbl = format!("match.ok.{}", id);
                    let err_lbl = format!("match.err.{}", id);
                    let end_lbl = format!("match.end.{}", id);

                    // Identifica qual braÃƒÂ§o ÃƒÂ© Some/Ok (tag == 1) e qual ÃƒÂ© None/Err (tag == 0)
                    let first_is_some_or_ok = match &arms[0].pattern {
                        MatchPattern::Variant { variant, .. } => {
                            matches!(variant.as_str(), "Some" | "Ok")
                        }
                        _ => true,
                    };
                    let (some_arm, none_arm) = if first_is_some_or_ok {
                        (&arms[0], &arms[1])
                    } else {
                        (&arms[1], &arms[0])
                    };

                    out.push_str(&format!(
                        "  br i1 {}, label %{}, label %{}\n",
                        tag_reg, ok_lbl, err_lbl
                    ));

                    // BraÃƒÂ§o Some / Ok
                    out.push_str(&format!("{}:\n", ok_lbl));
                    ctx.block_terminated = false;
                    if let MatchPattern::Variant {
                        binding: Some(b), ..
                    } = &some_arm.pattern
                    {
                        let pay_reg = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = extractvalue {} {}, 1\n",
                            pay_reg, scrut_t, scrut_v
                        ));
                        let slot = ctx.next_reg();
                        ctx.entry_allocas.push_str(&format!("  {} = alloca {}, align 4\n", slot, inner_ty));
                        out.push_str(&format!(
                            "  store {} {}, ptr {}, align 4\n",
                            inner_ty, pay_reg, slot
                        ));
                        ctx.var_ptrs.insert(b.clone(), (slot, inner_ty.clone()));
                    }
                    for s in &some_arm.body {
                        if ctx.block_terminated {
                            break;
                        }
                        Self::lower_stmt(out, s, ctx, fn_ret);
                    }
                    let ok_term = ctx.block_terminated;
                    if !ok_term {
                        out.push_str(&format!("  br label %{}\n", end_lbl));
                    }

                    // BraÃƒÂ§o None / Err
                    out.push_str(&format!("{}:\n", err_lbl));
                    ctx.block_terminated = false;
                    if let MatchPattern::Variant {
                        binding: Some(b), ..
                    } = &none_arm.pattern
                    {
                        let slot = ctx.next_reg();
                        ctx.entry_allocas.push_str(&format!("  {} = alloca i32, align 4\n", slot));
                        out.push_str(&format!("  store i32 0, ptr {}, align 4\n", slot));
                        ctx.var_ptrs.insert(b.clone(), (slot, "i32".to_string()));
                    }
                    for s in &none_arm.body {
                        if ctx.block_terminated {
                            break;
                        }
                        Self::lower_stmt(out, s, ctx, fn_ret);
                    }
                    let err_term = ctx.block_terminated;
                    if !err_term {
                        out.push_str(&format!("  br label %{}\n", end_lbl));
                    }

                    if !ok_term || !err_term {
                        out.push_str(&format!("{}:\n", end_lbl));
                        ctx.block_terminated = false;
                    }
                } else if let Some(first_arm) = arms.first() {
                    if let MatchPattern::Variant {
                        binding: Some(b), ..
                    } = &first_arm.pattern
                    {
                        let slot = ctx.next_reg();
                        ctx.entry_allocas.push_str(&format!("  {} = alloca {}, align 4\n", slot, scrut_t));
                        out.push_str(&format!(
                            "  store {} {}, ptr {}, align 4\n",
                            scrut_t, scrut_v, slot
                        ));
                        ctx.var_ptrs.insert(b.clone(), (slot, scrut_t));
                    }
                    for s in &first_arm.body {
                        if ctx.block_terminated {
                            break;
                        }
                        Self::lower_stmt(out, s, ctx, fn_ret);
                    }
                }
            }

            Stmt::Return {
                value: expr_opt, ..
            } => {
                if let Some(e) = expr_opt {
                    let (v, t) = Self::lower_expr(out, e, ctx, fn_ret.as_deref());
                    let ret_t = fn_ret.clone().unwrap_or(t.clone());
                    let coerced = Self::coerce_scalar(out, ctx, &v, &t, &ret_t);
                    out.push_str(&format!("  ret {} {}\n", ret_t, coerced));
                } else if fn_ret.as_deref() == Some("i32") {
                    out.push_str("  ret i32 0\n");
                } else {
                    out.push_str("  ret void\n");
                }
                ctx.block_terminated = true;
            }

            Stmt::ExprStmt { expr: e, .. } => {
                let _ = Self::lower_expr(out, e, ctx, None);
            }
        }
    }

    fn lower_expr(
        out: &mut String,
        expr: &Expr,
        ctx: &mut LlvmLoweringCtx,
        expected_ty: Option<&str>,
    ) -> (String, String) {
        match expr {
            Expr::IntLit(v, _) => {
                let ty = match expected_ty {
                    Some(t @ ("i8" | "i16" | "i32" | "i64")) => t.to_string(),
                    _ => "i32".to_string(),
                };
                (v.to_string(), ty)
            }
            Expr::FloatLit(v, _) => {
                let ty = match expected_ty {
                    Some("double") => "double".to_string(),
                    _ => "float".to_string(),
                };
                let lit = Self::format_llvm_float(*v, &ty);
                (lit, ty)
            }
            Expr::BoolLit(b, _) => (if *b { "1".to_string() } else { "0".to_string() }, "i1".to_string()),
            Expr::NullLit(_) => ("null".to_string(), "ptr".to_string()),
            Expr::StringLit(s, _) => {
                let unescaped = Self::unescape_rts_string(s);
                let (glob, _) = ctx.intern_string(&unescaped);
                (glob, "ptr".to_string())
            }
            Expr::Ident(name, _) => {
                if name == "None" {
                    if let Some(exp) = expected_ty {
                        if exp.starts_with('{') {
                            return ("zeroinitializer".to_string(), exp.to_string());
                        }
                    }
                    return ("zeroinitializer".to_string(), "{ i1, float }".to_string());
                }
                if let Some((slot, ty)) = ctx.var_ptrs.get(name).cloned() {
                    if ty.starts_with('[') {
                        return (slot, ty);
                    }
                    let r = ctx.next_reg();
                    out.push_str(&format!("  {} = load {}, ptr {}, align 4\n", r, ty, slot));
                    return (r, ty);
                }
                if let Some((reg, ty)) = ctx.param_vals.get(name).cloned() {
                    return (reg, ty);
                }
                if let Some((lit, ty)) = ctx.const_scalars.get(name).cloned() {
                    return (lit, ty);
                }
                ("0".to_string(), "i32".to_string())
            }
            Expr::Unary { op, expr: inner, .. } => match op {
                UnaryOp::Neg => {
                    if let Expr::IntLit(v, _) = inner.as_ref() {
                        let ty = match expected_ty {
                            Some(t @ ("i8" | "i16" | "i32" | "i64")) => t.to_string(),
                            _ => "i32".to_string(),
                        };
                        return (format!("-{}", v), ty);
                    }
                    let (in_v, in_t) = Self::lower_expr(out, inner, ctx, expected_ty);
                    let r = ctx.next_reg();
                    if in_t == "float" || in_t == "double" {
                        out.push_str(&format!("  {} = fneg fast {} {}\n", r, in_t, in_v));
                    } else {
                        out.push_str(&format!("  {} = sub {} 0, {}\n", r, in_t, in_v));
                    }
                    (r, in_t)
                }
                UnaryOp::Not => {
                    let (in_v, in_t) = Self::lower_expr(out, inner, ctx, Some("i1"));
                    let i1_v = Self::ensure_i1(out, ctx, &in_v, &in_t);
                    let r = ctx.next_reg();
                    out.push_str(&format!("  {} = xor i1 {}, true\n", r, i1_v));
                    (r, "i1".to_string())
                }
                UnaryOp::BitNot => {
                    let (in_v, in_t) = Self::lower_expr(out, inner, ctx, expected_ty);
                    let int_ty = match in_t.as_str() {
                        "i8" | "i16" | "i32" | "i64" => in_t.clone(),
                        _ => "i32".to_string(),
                    };
                    let val = Self::coerce_scalar(out, ctx, &in_v, &in_t, &int_ty);
                    let r = ctx.next_reg();
                    out.push_str(&format!("  {} = xor {} {}, -1\n", r, int_ty, val));
                    (r, int_ty)
                }
                UnaryOp::Deref | UnaryOp::AddrOf | UnaryOp::AddrOfMut => {
                    Self::lower_expr(out, inner, ctx, expected_ty)
                }
            },
            Expr::Binary {
                left, op, right, ..
            } => {
                if matches!(op, BinaryOp::And | BinaryOp::Or) {
                    let slot = ctx.next_reg();
                    ctx.entry_allocas
                        .push_str(&format!("  {} = alloca i1, align 1\n", slot));
                    let id = ctx.next_label_id();
                    let rhs_lbl = format!("sc.rhs.{}", id);
                    let end_lbl = format!("sc.end.{}", id);
                    let (l_v, l_t) = Self::lower_expr(out, left, ctx, Some("i1"));
                    let l_i1 = Self::ensure_i1(out, ctx, &l_v, &l_t);
                    if matches!(op, BinaryOp::And) {
                        out.push_str(&format!("  store i1 false, ptr {}, align 1\n", slot));
                        out.push_str(&format!(
                            "  br i1 {}, label %{}, label %{}\n",
                            l_i1, rhs_lbl, end_lbl
                        ));
                    } else {
                        out.push_str(&format!("  store i1 true, ptr {}, align 1\n", slot));
                        out.push_str(&format!(
                            "  br i1 {}, label %{}, label %{}\n",
                            l_i1, end_lbl, rhs_lbl
                        ));
                    }
                    out.push_str(&format!("{}:\n", rhs_lbl));
                    let (r_v, r_t) = Self::lower_expr(out, right, ctx, Some("i1"));
                    let r_i1 = Self::ensure_i1(out, ctx, &r_v, &r_t);
                    out.push_str(&format!("  store i1 {}, ptr {}, align 1\n", r_i1, slot));
                    out.push_str(&format!("  br label %{}\n", end_lbl));
                    out.push_str(&format!("{}:\n", end_lbl));
                    let dst = ctx.next_reg();
                    out.push_str(&format!("  {} = load i1, ptr {}, align 1\n", dst, slot));
                    return (dst, "i1".to_string());
                }
                let (l_v, l_t) = Self::lower_expr(out, left, ctx, expected_ty);
                let (r_v, r_t) = Self::lower_expr(out, right, ctx, Some(&l_t));
                let is_float = l_t == "float"
                    || l_t == "double"
                    || r_t == "float"
                    || r_t == "double"
                    || l_t.starts_with("%rts_")
                    || r_t.starts_with("%rts_");
                let is_lhs_unsigned = Self::is_expr_unsigned(left, ctx);
                let is_rhs_unsigned = Self::is_expr_unsigned(right, ctx);
                let is_cmp_op = matches!(
                    op,
                    BinaryOp::Eq
                        | BinaryOp::NotEq
                        | BinaryOp::Lt
                        | BinaryOp::LtEq
                        | BinaryOp::Gt
                        | BinaryOp::GtEq
                );
                let is_mixed_cmp = is_cmp_op
                    && !is_float
                    && !matches!(left.as_ref(), Expr::IntLit(_, _))
                    && !matches!(right.as_ref(), Expr::IntLit(_, _))
                    && (is_lhs_unsigned != is_rhs_unsigned);

                let common_ty = if is_float {
                    if l_t == "double" || r_t == "double" {
                        "double".to_string()
                    } else {
                        "float".to_string()
                    }
                } else if is_mixed_cmp || l_t == "i64" || r_t == "i64" {
                    "i64".to_string()
                } else {
                    l_t.clone()
                };

                let is_cmp_unsigned = if is_mixed_cmp {
                    false
                } else {
                    is_lhs_unsigned || is_rhs_unsigned
                };

                let lhs = Self::coerce_cast_scalar(
                    out,
                    ctx,
                    &l_v,
                    &l_t,
                    &common_ty,
                    is_lhs_unsigned,
                    !is_mixed_cmp && is_cmp_unsigned,
                );
                let rhs = Self::coerce_cast_scalar(
                    out,
                    ctx,
                    &r_v,
                    &r_t,
                    &common_ty,
                    is_rhs_unsigned,
                    !is_mixed_cmp && is_cmp_unsigned,
                );
                let dst = ctx.next_reg();

                match op {
                    BinaryOp::Add => {
                        if is_float {
                            out.push_str(&format!(
                                "  {} = fadd fast {} {}, {}\n",
                                dst, common_ty, lhs, rhs
                            ));
                        } else {
                            out.push_str(&format!(
                                "  {} = add {} {}, {}\n",
                                dst, common_ty, lhs, rhs
                            ));
                        }
                        (dst, common_ty)
                    }
                    BinaryOp::Sub => {
                        if is_float {
                            out.push_str(&format!(
                                "  {} = fsub fast {} {}, {}\n",
                                dst, common_ty, lhs, rhs
                            ));
                        } else {
                            out.push_str(&format!(
                                "  {} = sub {} {}, {}\n",
                                dst, common_ty, lhs, rhs
                            ));
                        }
                        (dst, common_ty)
                    }
                    BinaryOp::Mul => {
                        if is_float {
                            out.push_str(&format!(
                                "  {} = fmul fast {} {}, {}\n",
                                dst, common_ty, lhs, rhs
                            ));
                        } else {
                            out.push_str(&format!(
                                "  {} = mul {} {}, {}\n",
                                dst, common_ty, lhs, rhs
                            ));
                        }
                        (dst, common_ty)
                    }
                    BinaryOp::Div => {
                        if is_float {
                            out.push_str(&format!(
                                "  {} = fdiv fast {} {}, {}\n",
                                dst, common_ty, lhs, rhs
                            ));
                        } else if is_lhs_unsigned {
                            out.push_str(&format!(
                                "  {} = udiv {} {}, {}\n",
                                dst, common_ty, lhs, rhs
                            ));
                        } else {
                            out.push_str(&format!(
                                "  {} = sdiv {} {}, {}\n",
                                dst, common_ty, lhs, rhs
                            ));
                        }
                        (dst, common_ty)
                    }
                    BinaryOp::Rem => {
                        if is_float {
                            out.push_str(&format!(
                                "  {} = frem {} {}, {}\n",
                                dst, common_ty, lhs, rhs
                            ));
                        } else if is_lhs_unsigned {
                            out.push_str(&format!(
                                "  {} = urem {} {}, {}\n",
                                dst, common_ty, lhs, rhs
                            ));
                        } else {
                            out.push_str(&format!(
                                "  {} = srem {} {}, {}\n",
                                dst, common_ty, lhs, rhs
                            ));
                        }
                        (dst, common_ty)
                    }
                    BinaryOp::BitAnd => {
                        out.push_str(&format!(
                            "  {} = and {} {}, {}\n",
                            dst, common_ty, lhs, rhs
                        ));
                        (dst, common_ty)
                    }
                    BinaryOp::BitOr => {
                        out.push_str(&format!(
                            "  {} = or {} {}, {}\n",
                            dst, common_ty, lhs, rhs
                        ));
                        (dst, common_ty)
                    }
                    BinaryOp::BitXor => {
                        out.push_str(&format!(
                            "  {} = xor {} {}, {}\n",
                            dst, common_ty, lhs, rhs
                        ));
                        (dst, common_ty)
                    }
                    BinaryOp::Shl => {
                        out.push_str(&format!(
                            "  {} = shl {} {}, {}\n",
                            dst, common_ty, lhs, rhs
                        ));
                        (dst, common_ty)
                    }
                    BinaryOp::Shr => {
                        let op_name = if is_lhs_unsigned { "lshr" } else { "ashr" };
                        out.push_str(&format!(
                            "  {} = {} {} {}, {}\n",
                            dst, op_name, common_ty, lhs, rhs
                        ));
                        (dst, common_ty)
                    }
                    BinaryOp::Eq
                    | BinaryOp::NotEq
                    | BinaryOp::Lt
                    | BinaryOp::LtEq
                    | BinaryOp::Gt
                    | BinaryOp::GtEq => {
                        if is_float {
                            let pred = match op {
                                BinaryOp::Eq => "oeq",
                                BinaryOp::NotEq => "one",
                                BinaryOp::Lt => "olt",
                                BinaryOp::LtEq => "ole",
                                BinaryOp::Gt => "ogt",
                                BinaryOp::GtEq => "oge",
                                _ => "oeq",
                            };
                            out.push_str(&format!(
                                "  {} = fcmp fast {} {} {}, {}\n",
                                dst, pred, common_ty, lhs, rhs
                            ));
                        } else {
                            let pred = match (op, is_cmp_unsigned) {
                                (BinaryOp::Eq, _) => "eq",
                                (BinaryOp::NotEq, _) => "ne",
                                (BinaryOp::Lt, true) => "ult",
                                (BinaryOp::Lt, false) => "slt",
                                (BinaryOp::LtEq, true) => "ule",
                                (BinaryOp::LtEq, false) => "sle",
                                (BinaryOp::Gt, true) => "ugt",
                                (BinaryOp::Gt, false) => "sgt",
                                (BinaryOp::GtEq, true) => "uge",
                                (BinaryOp::GtEq, false) => "sge",
                                _ => "eq",
                            };
                            out.push_str(&format!(
                                "  {} = icmp {} {} {}, {}\n",
                                dst, pred, common_ty, lhs, rhs
                            ));
                        }
                        (dst, "i1".to_string())
                    }
                    BinaryOp::And => {
                        let l_i1 = Self::ensure_i1(out, ctx, &l_v, &l_t);
                        let r_i1 = Self::ensure_i1(out, ctx, &r_v, &r_t);
                        out.push_str(&format!("  {} = and i1 {}, {}\n", dst, l_i1, r_i1));
                        (dst, "i1".to_string())
                    }
                    BinaryOp::Or => {
                        let l_i1 = Self::ensure_i1(out, ctx, &l_v, &l_t);
                        let r_i1 = Self::ensure_i1(out, ctx, &r_v, &r_t);
                        out.push_str(&format!("  {} = or i1 {}, {}\n", dst, l_i1, r_i1));
                        (dst, "i1".to_string())
                    }
                }
            }

            Expr::FieldAccess {
                receiver, field, ..
            } => {
                // Caso A: Leitura de coluna SoA `pos[i].py`
                if let Expr::Index {
                    receiver: col_expr,
                    index,
                    ..
                } = receiver.as_ref()
                {
                    if let Expr::Ident(col_name, _) = col_expr.as_ref() {
                        if let Some(comp_name) = ctx.soa_columns.get(col_name).cloned() {
                            let field_idx = ctx
                                .component_soa_fields
                                .get(&(comp_name.clone(), field.clone()))
                                .copied()
                                .unwrap_or(0);
                            let field_ty = ctx
                                .component_soa_field_types
                                .get(&(comp_name.clone(), field.clone()))
                                .cloned()
                                .unwrap_or_else(|| "float".to_string());
                            let field_align = Self::llvm_align_for_ty(&field_ty);
                            let col_reg = ctx
                                .param_vals
                                .get(col_name)
                                .map(|(r, _)| r.clone())
                                .unwrap_or_else(|| format!("%arg_{}", col_name));
                            let (idx_v, idx_t) = Self::lower_expr(out, index, ctx, Some("i64"));
                            let idx_64 = Self::ensure_i64(out, ctx, &idx_v, &idx_t);

                            let field_ptr_gep = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = getelementptr inbounds %{}_soa_column_t, ptr {}, i32 0, i32 {}\n",
                                field_ptr_gep, comp_name, col_reg, field_idx
                            ));
                            let base_ptr = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = load ptr, ptr {}, align 8\n",
                                base_ptr, field_ptr_gep
                            ));
                            let elem_gep = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = getelementptr inbounds {}, ptr {}, i64 {}\n",
                                elem_gep, field_ty, base_ptr, idx_64
                            ));
                            let val_reg = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = load {}, ptr {}, align {}\n",
                                val_reg, field_ty, elem_gep, field_align
                            ));
                            return (val_reg, field_ty);
                        }
                    }
                }

                // Caso B: `time.fixed_delta`
                if field == "fixed_delta" {
                    let (rec_v, _) = Self::lower_expr(out, receiver, ctx, None);
                    let gep = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = getelementptr inbounds %TimeStep_t, ptr {}, i32 0, i32 0\n",
                        gep, rec_v
                    ));
                    let val = ctx.next_reg();
                    out.push_str(&format!("  {} = load float, ptr {}, align 4\n", val, gep));
                    return (val, "float".to_string());
                }

                // Caso C: Struct local/aninhada, slice[i].field, ou vec2/vec3/vec4/quat (.x/.y/.z/.w)
                let vec_lane = match field.as_str() {
                    "x" => Some(0),
                    "y" => Some(1),
                    "z" => Some(2),
                    "w" => Some(3),
                    _ => None,
                };
                if let Some((rec_ptr, rec_ty)) = Self::lower_lvalue_ptr(out, receiver, ctx) {
                    if let Some(lane_idx) = vec_lane {
                        if matches!(
                            rec_ty.as_str(),
                            "%rts_vec2_t" | "%rts_vec3_t" | "%rts_vec4_t" | "%rts_quat_t"
                        ) {
                            let gep = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 {}\n",
                                gep, rec_ty, rec_ptr, lane_idx
                            ));
                            let val = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = load float, ptr {}, align 4\n",
                                val, gep
                            ));
                            return (val, "float".to_string());
                        }
                    }
                    if rec_ty.starts_with('%') && rec_ty.ends_with("_t") {
                        let s_name = &rec_ty[1..rec_ty.len() - 2];
                        if let Some((f_idx, f_ty)) = ctx
                            .struct_field_indices
                            .get(&(s_name.to_string(), field.clone()))
                            .cloned()
                        {
                            let f_align = Self::llvm_align_for_ty(&f_ty);
                            let gep = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 {}\n",
                                gep, rec_ty, rec_ptr, f_idx
                            ));
                            let val = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = load {}, ptr {}, align {}\n",
                                val, f_ty, gep, f_align
                            ));
                            return (val, f_ty);
                        }
                    }
                } else {
                    let (rec_val, rec_ty) = Self::lower_expr(out, receiver, ctx, None);
                    if let Some(lane_idx) = vec_lane {
                        if matches!(
                            rec_ty.as_str(),
                            "%rts_vec2_t" | "%rts_vec3_t" | "%rts_vec4_t" | "%rts_quat_t"
                        ) {
                            let ext = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = extractvalue {} {}, {}\n",
                                ext, rec_ty, rec_val, lane_idx
                            ));
                            return (ext, "float".to_string());
                        }
                    }
                    if rec_ty.starts_with('%') && rec_ty.ends_with("_t") {
                        let s_name = &rec_ty[1..rec_ty.len() - 2];
                        if let Some((f_idx, f_ty)) = ctx
                            .struct_field_indices
                            .get(&(s_name.to_string(), field.clone()))
                            .cloned()
                        {
                            let ext = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = extractvalue {} {}, {}\n",
                                ext, rec_ty, rec_val, f_idx
                            ));
                            return (ext, f_ty);
                        }
                    }
                }

                ("0.0".to_string(), "float".to_string())
            }

            Expr::Index {
                receiver, index, ..
            } => {
                if let Some((slice_val, elem_ty)) =
                    Self::resolve_slice_value_and_elem(out, receiver, ctx)
                {
                    let data_ptr = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = extractvalue %rts_slice_t {}, 0\n",
                        data_ptr, slice_val
                    ));
                    let (idx_v, idx_t) = Self::lower_expr(out, index, ctx, Some("i64"));
                    let idx_64 = Self::ensure_i64(out, ctx, &idx_v, &idx_t);
                    let el_align = Self::llvm_align_for_ty(&elem_ty);
                    let gep = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = getelementptr inbounds {}, ptr {}, i64 {}\n",
                        gep, elem_ty, data_ptr, idx_64
                    ));
                    let val = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = load {}, ptr {}, align {}\n",
                        val, elem_ty, gep, el_align
                    ));
                    return (val, elem_ty);
                }
                if let Expr::Ident(arr_name, _) = receiver.as_ref() {
                    if let Some((glob_ptr, arr_ty)) = ctx.const_arrays.get(arr_name).cloned() {
                        if arr_ty.starts_with('[') {
                            let elem_ty = arr_ty
                                .split(" x ")
                                .nth(1)
                                .map(|s| s.trim_end_matches(']').to_string())
                                .unwrap_or_else(|| "i32".to_string());
                            let (idx_v, idx_t) = Self::lower_expr(out, index, ctx, Some("i64"));
                            let idx_64 = Self::ensure_i64(out, ctx, &idx_v, &idx_t);
                            let gep = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = getelementptr inbounds {}, ptr {}, i64 0, i64 {}\n",
                                gep, arr_ty, glob_ptr, idx_64
                            ));
                            let el_align = Self::llvm_align_for_ty(&elem_ty);
                            let val = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = load {}, ptr {}, align {}\n",
                                val, elem_ty, gep, el_align
                            ));
                            return (val, elem_ty);
                        }
                    }
                    if let Some((slot, arr_ty)) = ctx.var_ptrs.get(arr_name).cloned() {
                        if arr_ty.starts_with('[') {
                            let elem_ty = arr_ty
                                .split(" x ")
                                .nth(1)
                                .map(|s| s.trim_end_matches(']').to_string())
                                .unwrap_or_else(|| "float".to_string());
                            let (idx_v, idx_t) = Self::lower_expr(out, index, ctx, Some("i64"));
                            let idx_64 = Self::ensure_i64(out, ctx, &idx_v, &idx_t);
                            let gep = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = getelementptr inbounds {}, ptr {}, i64 0, i64 {}\n",
                                gep, arr_ty, slot, idx_64
                            ));
                            let el_align = Self::llvm_align_for_ty(&elem_ty);
                            let val = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = load {}, ptr {}, align {}\n",
                                val, elem_ty, gep, el_align
                            ));
                            return (val, elem_ty);
                        }
                    }
                }
                ("0.0".to_string(), "float".to_string())
            }

            Expr::MethodCall {
                receiver,
                method,
                args,
                ..
            } => {
                if matches!(
                    method.as_str(),
                    "clear"
                        | "push_byte"
                        | "push_str"
                        | "push_u32"
                        | "push_u64"
                        | "push_i32"
                        | "push_hex"
                        | "push_f32"
                        | "len"
                        | "capacity"
                        | "as_str"
                ) {
                    let lval_opt = Self::lower_lvalue_ptr(out, receiver, ctx).or_else(|| {
                        if matches!(method.as_str(), "len" | "capacity" | "as_str") {
                            let (rv, rt) = Self::lower_expr(out, receiver, ctx, None);
                            if Self::fixed_str_cap_from_ll_ty(&rt).is_some() {
                                let tmp = ctx.next_reg();
                                ctx.entry_allocas
                                    .push_str(&format!("  {} = alloca {}, align 4\n", tmp, rt));
                                out.push_str(&format!(
                                    "  store {} {}, ptr {}, align 4\n",
                                    rt, rv, tmp
                                ));
                                return Some((tmp, rt));
                            }
                        }
                        None
                    });
                    if let Some((fs_ptr, fs_ll_ty)) = lval_opt {
                        if let Some(cap) = Self::fixed_str_cap_from_ll_ty(&fs_ll_ty) {
                            match method.as_str() {
                                "clear" => {
                                    out.push_str(&format!(
                                        "  call void @__rts_fixed_str_clear(ptr {})\n",
                                        fs_ptr
                                    ));
                                    return ("0".to_string(), "i32".to_string());
                                }
                                "push_byte" if args.len() == 1 => {
                                    let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("i8"));
                                    let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i8");
                                    out.push_str(&format!(
                                        "  call void @__rts_fixed_str_push_byte(ptr {}, i32 {}, i8 {})\n",
                                        fs_ptr, cap, vc
                                    ));
                                    return ("0".to_string(), "i32".to_string());
                                }
                                "push_str" if args.len() == 1 => {
                                    let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                                    let sc = Self::coerce_scalar(out, ctx, &sv, &st, "ptr");
                                    out.push_str(&format!(
                                        "  call void @__rts_fixed_str_push_cstr(ptr {}, i32 {}, ptr {})\n",
                                        fs_ptr, cap, sc
                                    ));
                                    return ("0".to_string(), "i32".to_string());
                                }
                                "push_u32" if args.len() == 1 => {
                                    let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                                    let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i32");
                                    out.push_str(&format!(
                                        "  call void @__rts_fixed_str_push_u32(ptr {}, i32 {}, i32 {})\n",
                                        fs_ptr, cap, vc
                                    ));
                                    return ("0".to_string(), "i32".to_string());
                                }
                                "push_u64" if args.len() == 1 => {
                                    let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                                    let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i64");
                                    out.push_str(&format!(
                                        "  call void @__rts_fixed_str_push_u64(ptr {}, i32 {}, i64 {})\n",
                                        fs_ptr, cap, vc
                                    ));
                                    return ("0".to_string(), "i32".to_string());
                                }
                                "push_i32" if args.len() == 1 => {
                                    let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                                    let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i32");
                                    out.push_str(&format!(
                                        "  call void @__rts_fixed_str_push_i32(ptr {}, i32 {}, i32 {})\n",
                                        fs_ptr, cap, vc
                                    ));
                                    return ("0".to_string(), "i32".to_string());
                                }
                                "push_hex" if args.len() == 1 => {
                                    let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                                    let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i32");
                                    out.push_str(&format!(
                                        "  call void @__rts_fixed_str_push_hex(ptr {}, i32 {}, i32 {})\n",
                                        fs_ptr, cap, vc
                                    ));
                                    return ("0".to_string(), "i32".to_string());
                                }
                                "push_f32" if args.len() == 2 => {
                                    let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("float"));
                                    let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "float");
                                    let (dv, dt) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                                    let dc = Self::coerce_scalar(out, ctx, &dv, &dt, "i32");
                                    out.push_str(&format!(
                                        "  call void @__rts_fixed_str_push_f32(ptr {}, i32 {}, float {}, i32 {})\n",
                                        fs_ptr, cap, vc, dc
                                    ));
                                    return ("0".to_string(), "i32".to_string());
                                }
                                "len" => {
                                    let raw = ctx.next_reg();
                                    out.push_str(&format!(
                                        "  {} = load i32, ptr {}, align 4\n",
                                        raw, fs_ptr
                                    ));
                                    let ext = ctx.next_reg();
                                    out.push_str(&format!("  {} = zext i32 {} to i64\n", ext, raw));
                                    return (ext, "i64".to_string());
                                }
                                "capacity" => {
                                    return (cap.to_string(), "i64".to_string());
                                }
                                "as_str" => {
                                    let ptr_r = ctx.next_reg();
                                    out.push_str(&format!(
                                        "  {} = getelementptr inbounds i8, ptr {}, i64 4\n",
                                        ptr_r, fs_ptr
                                    ));
                                    return (ptr_r, "ptr".to_string());
                                }
                                _ => {}
                            }
                        }
                    }
                }

                if let Expr::Ident(rec_name, _) = receiver.as_ref() {
                    if let Some(cap_kind) = ctx.hw_caps.get(rec_name).cloned() {
                        let cap_ptr = ctx
                            .param_vals
                            .get(rec_name)
                            .map(|(r, _)| r.clone())
                            .unwrap_or_else(|| format!("%arg_{}", rec_name));
                        let base_addr = ctx.hw_cap_addrs.get(rec_name).copied().unwrap_or(0);
                        if let Some(res) = Self::lower_hal_method_call(
                            out,
                            ctx,
                            &cap_kind,
                            &cap_ptr,
                            base_addr,
                            method,
                            args,
                        ) {
                            return res;
                        }
                    }
                }

                if method == "byte_at" && args.len() == 1 {
                    let rec_ll = Self::infer_llvm_expr_ty(receiver, ctx);
                    if rec_ll == "ptr" {
                        let (rv, rt) = Self::lower_expr(out, receiver, ctx, Some("ptr"));
                        let rc = Self::coerce_scalar(out, ctx, &rv, &rt, "ptr");
                        let (iv, it) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                        let ic = Self::coerce_scalar(out, ctx, &iv, &it, "i64");
                        let r = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = call i8 @__rts_str_byte_at(ptr {}, i64 {})\n",
                            r, rc, ic
                        ));
                        return (r, "i8".to_string());
                    }
                }

                if method == "len" {
                    if let Some((slice_val, _)) =
                        Self::resolve_slice_value_and_elem(out, receiver, ctx)
                    {
                        let len_r = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = extractvalue %rts_slice_t {}, 1\n",
                            len_r, slice_val
                        ));
                        return (len_r, "i64".to_string());
                    }
                    if let Expr::Ident(col_name, _) = receiver.as_ref() {
                        if let Some(comp_name) = ctx.soa_columns.get(col_name).cloned() {
                            let count_field_idx = ctx
                                .component_soa_fields
                                .iter()
                                .filter(|((c, f), _)| c == &comp_name && !f.contains('.'))
                                .map(|(_, idx)| *idx)
                                .max()
                                .unwrap_or(0)
                                + 2;
                            let col_reg = ctx
                                .param_vals
                                .get(col_name)
                                .map(|(r, _)| r.clone())
                                .unwrap_or_else(|| format!("%arg_{}", col_name));
                            let gep = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = getelementptr inbounds %{}_soa_column_t, ptr {}, i32 0, i32 {}\n",
                                gep, comp_name, col_reg, count_field_idx
                            ));
                            let cnt = ctx.next_reg();
                            out.push_str(&format!("  {} = load i64, ptr {}, align 8\n", cnt, gep));
                            return (cnt, "i64".to_string());
                        }
                    }
                    let rec_ll = Self::infer_llvm_expr_ty(receiver, ctx);
                    if rec_ll == "ptr" {
                        let (rv, rt) = Self::lower_expr(out, receiver, ctx, Some("ptr"));
                        let rc = Self::coerce_scalar(out, ctx, &rv, &rt, "ptr");
                        let r = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = call i64 @__rts_str_len(ptr {})\n",
                            r, rc
                        ));
                        return (r, "i64".to_string());
                    }
                    return ("0".to_string(), "i64".to_string());
                }

                if method == "fill" && args.len() == 1 {
                    if let Some((slice_val, elem_ty)) =
                        Self::resolve_slice_value_and_elem(out, receiver, ctx)
                    {
                        let data_ptr = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = extractvalue %rts_slice_t {}, 0\n",
                            data_ptr, slice_val
                        ));
                        let len_r = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = extractvalue %rts_slice_t {}, 1\n",
                            len_r, slice_val
                        ));
                        let (fill_v, fill_t) =
                            Self::lower_expr(out, &args[0], ctx, Some(&elem_ty));
                        let fill_c =
                            Self::coerce_scalar(out, ctx, &fill_v, &fill_t, &elem_ty);
                        let el_align = Self::llvm_align_for_ty(&elem_ty);
                        let idx_slot = ctx.next_reg();
                        ctx.entry_allocas
                            .push_str(&format!("  {} = alloca i64, align 8\n", idx_slot));
                        out.push_str(&format!("  store i64 0, ptr {}, align 8\n", idx_slot));
                        let id = ctx.next_label_id();
                        let cond_lbl = format!("fill.cond.{}", id);
                        let body_lbl = format!("fill.body.{}", id);
                        let end_lbl = format!("fill.end.{}", id);
                        out.push_str(&format!("  br label %{}\n", cond_lbl));
                        out.push_str(&format!("{}:\n", cond_lbl));
                        let cur = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = load i64, ptr {}, align 8\n",
                            cur, idx_slot
                        ));
                        let cmp = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = icmp ult i64 {}, {}\n",
                            cmp, cur, len_r
                        ));
                        out.push_str(&format!(
                            "  br i1 {}, label %{}, label %{}\n",
                            cmp, body_lbl, end_lbl
                        ));
                        out.push_str(&format!("{}:\n", body_lbl));
                        let gep = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = getelementptr inbounds {}, ptr {}, i64 {}\n",
                            gep, elem_ty, data_ptr, cur
                        ));
                        out.push_str(&format!(
                            "  store {} {}, ptr {}, align {}\n",
                            elem_ty, fill_c, gep, el_align
                        ));
                        let nxt = ctx.next_reg();
                        out.push_str(&format!("  {} = add i64 {}, 1\n", nxt, cur));
                        out.push_str(&format!(
                            "  store i64 {}, ptr {}, align 8\n",
                            nxt, idx_slot
                        ));
                        out.push_str(&format!("  br label %{}\n", cond_lbl));
                        out.push_str(&format!("{}:\n", end_lbl));
                        return ("0".to_string(), "i32".to_string());
                    }
                }

                if ctx.module_fn_names.contains(method) {
                    let (rec_v, rec_t) = Self::lower_expr(out, receiver, ctx, None);
                    let mut call_args = vec![format!("{} {}", rec_t, rec_v)];
                    let param_tys = ctx.fn_param_types.get(method).cloned().unwrap_or_default();
                    for (i, a) in args.iter().enumerate() {
                        let exp = param_tys.get(i + 1).map(|s| s.as_str());
                        let (av, at) = Self::lower_expr(out, a, ctx, exp);
                        let target_t = exp.unwrap_or(&at);
                        let coerced = Self::coerce_scalar(out, ctx, &av, &at, target_t);
                        call_args.push(format!("{} {}", target_t, coerced));
                    }
                    let callee = format!("{}_{}", ctx.mod_prefix, method);
                    if let Some(Some(ret_t)) = ctx.fn_return_types.get(method).cloned() {
                        let dst = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = call {} @{}({})\n",
                            dst,
                            ret_t,
                            callee,
                            call_args.join(", ")
                        ));
                        return (dst, ret_t);
                    } else {
                        out.push_str(&format!(
                            "  call void @{}({})\n",
                            callee,
                            call_args.join(", ")
                        ));
                        return ("0".to_string(), "i32".to_string());
                    }
                }

                for a in args {
                    let _ = Self::lower_expr(out, a, ctx, None);
                }
                ("0".to_string(), "i32".to_string())
            }

            Expr::StaticCall {
                namespace,
                func,
                args,
                ..
            } => {
                // 0. Fixed-size zero-heap strings (`str64::new()`, `str128::from(...)`, etc.)
                if matches!(namespace.as_str(), "str64" | "str128" | "str256") {
                    let (ll_ty, cap) = match namespace.as_str() {
                        "str64" => ("%rts_str64_t", 64),
                        "str128" => ("%rts_str128_t", 128),
                        _ => ("%rts_str256_t", 256),
                    };
                    if func == "new" {
                        return ("zeroinitializer".to_string(), ll_ty.to_string());
                    }
                    if func == "from" && args.len() == 1 {
                        let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                        let sc = Self::coerce_scalar(out, ctx, &sv, &st, "ptr");
                        let tmp = ctx.next_reg();
                        ctx.entry_allocas
                            .push_str(&format!("  {} = alloca {}, align 4\n", tmp, ll_ty));
                        out.push_str(&format!(
                            "  store {} zeroinitializer, ptr {}, align 4\n",
                            ll_ty, tmp
                        ));
                        out.push_str(&format!(
                            "  call void @__rts_fixed_str_push_cstr(ptr {}, i32 {}, ptr {})\n",
                            tmp, cap, sc
                        ));
                        let loaded = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = load {}, ptr {}, align 4\n",
                            loaded, ll_ty, tmp
                        ));
                        return (loaded, ll_ty.to_string());
                    }
                }

                // 1. Console Intrinsics (`io::println`, `io::print_f32`, `io::print_i32`, `io::print_u32`)
                if namespace == "io" || namespace == "core.io" {
                    match func.as_str() {
                        "println" if args.len() == 1 => {
                            let (s_v, _) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                            let dst = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = call i32 (ptr, ...) @printf(ptr @.str.fmt_ln, ptr {})\n",
                                dst, s_v
                            ));
                            return (dst, "i32".to_string());
                        }
                        "print_f32" if args.len() == 2 => {
                            let (s_v, _) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                            let (f_v, f_t) = Self::lower_expr(out, &args[1], ctx, Some("float"));
                            let f_dbl = if f_t == "double" {
                                f_v
                            } else {
                                let ext = ctx.next_reg();
                                out.push_str(&format!(
                                    "  {} = fpext float {} to double\n",
                                    ext, f_v
                                ));
                                ext
                            };
                            let dst = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = call i32 (ptr, ...) @printf(ptr @.str.fmt_f32, ptr {}, double {})\n",
                                dst, s_v, f_dbl
                            ));
                            return (dst, "i32".to_string());
                        }
                        "print_i32" | "print_u32" if args.len() == 2 => {
                            let fmt_glob = if func == "print_i32" {
                                "@.str.fmt_i32"
                            } else {
                                "@.str.fmt_u32"
                            };
                            let (s_v, _) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                            let (i_v, i_t) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                            let i_32 = Self::coerce_scalar(out, ctx, &i_v, &i_t, "i32");
                            let dst = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = call i32 (ptr, ...) @printf(ptr {}, ptr {}, i32 {})\n",
                                dst, fmt_glob, s_v, i_32
                            ));
                            return (dst, "i32".to_string());
                        }
                        _ => {}
                    }
                }

                // 1.5. Memory Intrinsics (`core.mem` / `mem::*`)
                if namespace == "mem" || namespace == "core.mem" {
                    match func.as_str() {
                        "addr_of" if args.len() == 1 => {
                            if let Some((ptr_reg, _)) = Self::lower_lvalue_ptr(out, &args[0], ctx) {
                                let dst = ctx.next_reg();
                                out.push_str(&format!("  {} = ptrtoint ptr {} to i64\n", dst, ptr_reg));
                                return (dst, "i64".to_string());
                            }
                            return ("0".to_string(), "i64".to_string());
                        }
                        "slice_ptr" if args.len() == 1 => {
                            let sv = if let Some((sval, _)) =
                                Self::resolve_slice_value_and_elem(out, &args[0], ctx)
                            {
                                sval
                            } else {
                                Self::lower_expr(out, &args[0], ctx, Some("%rts_slice_t")).0
                            };
                            let dp = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = extractvalue %rts_slice_t {}, 0\n",
                                dp, sv
                            ));
                            let dst = ctx.next_reg();
                            out.push_str(&format!("  {} = ptrtoint ptr {} to i64\n", dst, dp));
                            return (dst, "i64".to_string());
                        }
                        "f32_from_bits" if args.len() == 1 => {
                            let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                            let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i32");
                            let dst = ctx.next_reg();
                            out.push_str(&format!("  {} = bitcast i32 {} to float\n", dst, vc));
                            return (dst, "float".to_string());
                        }
                        "f32_to_bits" if args.len() == 1 => {
                            let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("float"));
                            let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "float");
                            let dst = ctx.next_reg();
                            out.push_str(&format!("  {} = bitcast float {} to i32\n", dst, vc));
                            return (dst, "i32".to_string());
                        }
                        "copy" if args.len() == 3 => {
                            let (dv, dt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                            let d64 = Self::coerce_scalar(out, ctx, &dv, &dt, "i64");
                            let (sv, st) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                            let s64 = Self::coerce_scalar(out, ctx, &sv, &st, "i64");
                            let (zv, zt) = Self::lower_expr(out, &args[2], ctx, Some("i64"));
                            let z64 = Self::coerce_scalar(out, ctx, &zv, &zt, "i64");
                            let dp = ctx.next_reg();
                            let sp = ctx.next_reg();
                            out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", dp, d64));
                            out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", sp, s64));
                            out.push_str(&format!(
                                "  call void @llvm.memcpy.p0.p0.i64(ptr {}, ptr {}, i64 {}, i1 false)\n",
                                dp, sp, z64
                            ));
                            return ("0".to_string(), "i32".to_string());
                        }
                        "zero" if args.len() == 2 => {
                            let (dv, dt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                            let d64 = Self::coerce_scalar(out, ctx, &dv, &dt, "i64");
                            let (zv, zt) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                            let z64 = Self::coerce_scalar(out, ctx, &zv, &zt, "i64");
                            let dp = ctx.next_reg();
                            out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", dp, d64));
                            out.push_str(&format!(
                                "  call void @llvm.memset.p0.i64(ptr {}, i8 0, i64 {}, i1 false)\n",
                                dp, z64
                            ));
                            return ("0".to_string(), "i32".to_string());
                        }
                        "alloc_aligned" if args.len() == 2 => {
                            let (zv, zt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                            let z64 = Self::coerce_scalar(out, ctx, &zv, &zt, "i64");
                            let (av, at) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                            let a64 = Self::coerce_scalar(out, ctx, &av, &at, "i64");
                            let p = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = call noalias ptr @_aligned_malloc(i64 {}, i64 {})\n",
                                p, z64, a64
                            ));
                            let dst = ctx.next_reg();
                            out.push_str(&format!("  {} = ptrtoint ptr {} to i64\n", dst, p));
                            return (dst, "i64".to_string());
                        }
                        "free_aligned" if args.len() == 1 => {
                            let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                            let p64 = Self::coerce_scalar(out, ctx, &pv, &pt, "i64");
                            let p = ctx.next_reg();
                            out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", p, p64));
                            out.push_str(&format!("  call void @_aligned_free(ptr {})\n", p));
                            return ("0".to_string(), "i32".to_string());
                        }
                        "str_len" if args.len() == 1 => {
                            let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                            let sp = Self::coerce_scalar(out, ctx, &sv, &st, "ptr");
                            let dst = ctx.next_reg();
                            out.push_str(&format!("  {} = call i64 @strlen(ptr {})\n", dst, sp));
                            return (dst, "i64".to_string());
                        }
                        "str_byte" if args.len() == 2 => {
                            let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                            let sp = Self::coerce_scalar(out, ctx, &sv, &st, "ptr");
                            let (iv, it) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                            let i64v = Self::coerce_scalar(out, ctx, &iv, &it, "i64");
                            let gep = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = getelementptr inbounds i8, ptr {}, i64 {}\n",
                                gep, sp, i64v
                            ));
                            let dst = ctx.next_reg();
                            out.push_str(&format!("  {} = load i8, ptr {}, align 1\n", dst, gep));
                            return (dst, "i8".to_string());
                        }
                        _ => {}
                    }
                }

                // 2. Math Intrinsics (`math::sqrt`, `math::sin`, `math::cos`, `math::tan`, `math::asin`, ...)
                if namespace == "math" || namespace == "core.math" {
                    match func.as_str() {
                        "sqrt" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "tanh"
                        | "exp" | "log" | "abs" | "floor" | "ceil" | "round"
                            if args.len() == 1 =>
                        {
                            let intr = match func.as_str() {
                                "abs" => "@llvm.fabs.f32",
                                other => match other {
                                    "sqrt" => "@llvm.sqrt.f32",
                                    "sin" => "@llvm.sin.f32",
                                    "cos" => "@llvm.cos.f32",
                                    "tan" => "@tanf",
                                    "asin" => "@asinf",
                                    "acos" => "@acosf",
                                    "atan" => "@atanf",
                                    "tanh" => "@tanhf",
                                    "exp" => "@llvm.exp.f32",
                                    "log" => "@logf",
                                    "floor" => "@llvm.floor.f32",
                                    "ceil" => "@llvm.ceil.f32",
                                    _ => "@llvm.round.f32",
                                },
                            };
                            let (a_v, a_t) = Self::lower_expr(out, &args[0], ctx, Some("float"));
                            let a_f32 = Self::coerce_scalar(out, ctx, &a_v, &a_t, "float");
                            let dst = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = call fast float {}(float {})\n",
                                dst, intr, a_f32
                            ));
                            return (dst, "float".to_string());
                        }
                        "pow" | "atan2" if args.len() == 2 => {
                            let intr = if func == "atan2" { "@atan2f" } else { "@powf" };
                            let (av, at) = Self::lower_expr(out, &args[0], ctx, Some("float"));
                            let af = Self::coerce_scalar(out, ctx, &av, &at, "float");
                            let (bv, bt) = Self::lower_expr(out, &args[1], ctx, Some("float"));
                            let bf = Self::coerce_scalar(out, ctx, &bv, &bt, "float");
                            let dst = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = call fast float {}(float {}, float {})\n",
                                dst, intr, af, bf
                            ));
                            return (dst, "float".to_string());
                        }
                        "min" | "max" if args.len() == 2 => {
                            let (av, at) = Self::lower_expr(out, &args[0], ctx, Some("float"));
                            let af = Self::coerce_scalar(out, ctx, &av, &at, "float");
                            let (bv, bt) = Self::lower_expr(out, &args[1], ctx, Some("float"));
                            let bf = Self::coerce_scalar(out, ctx, &bv, &bt, "float");
                            let pred = if func == "min" { "olt" } else { "ogt" };
                            let cmp = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = fcmp fast {} float {}, {}\n",
                                cmp, pred, af, bf
                            ));
                            let dst = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = select i1 {}, float {}, float {}\n",
                                dst, cmp, af, bf
                            ));
                            return (dst, "float".to_string());
                        }
                        "f32_from_bits" if args.len() == 1 => {
                            let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                            let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i32");
                            let dst = ctx.next_reg();
                            out.push_str(&format!("  {} = bitcast i32 {} to float\n", dst, vc));
                            return (dst, "float".to_string());
                        }
                        "f32_to_bits" if args.len() == 1 => {
                            let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("float"));
                            let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "float");
                            let dst = ctx.next_reg();
                            out.push_str(&format!("  {} = bitcast float {} to i32\n", dst, vc));
                            return (dst, "i32".to_string());
                        }
                        "clamp" if args.len() == 3 => {
                            let (x_v, x_t) = Self::lower_expr(out, &args[0], ctx, Some("float"));
                            let x = Self::coerce_scalar(out, ctx, &x_v, &x_t, "float");
                            let (lo_v, lo_t) = Self::lower_expr(out, &args[1], ctx, Some("float"));
                            let lo = Self::coerce_scalar(out, ctx, &lo_v, &lo_t, "float");
                            let (hi_v, hi_t) = Self::lower_expr(out, &args[2], ctx, Some("float"));
                            let hi = Self::coerce_scalar(out, ctx, &hi_v, &hi_t, "float");
                            let cmp_lo = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = fcmp fast olt float {}, {}\n",
                                cmp_lo, x, lo
                            ));
                            let max_lo = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = select i1 {}, float {}, float {}\n",
                                max_lo, cmp_lo, lo, x
                            ));
                            let cmp_hi = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = fcmp fast ogt float {}, {}\n",
                                cmp_hi, max_lo, hi
                            ));
                            let res = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = select i1 {}, float {}, float {}\n",
                                res, cmp_hi, hi, max_lo
                            ));
                            return (res, "float".to_string());
                        }
                        "lerp" if args.len() == 3 => {
                            let (a_v, a_t) = Self::lower_expr(out, &args[0], ctx, Some("float"));
                            let a = Self::coerce_scalar(out, ctx, &a_v, &a_t, "float");
                            let (b_v, b_t) = Self::lower_expr(out, &args[1], ctx, Some("float"));
                            let b = Self::coerce_scalar(out, ctx, &b_v, &b_t, "float");
                            let (t_v, t_t) = Self::lower_expr(out, &args[2], ctx, Some("float"));
                            let t = Self::coerce_scalar(out, ctx, &t_v, &t_t, "float");
                            let diff = ctx.next_reg();
                            out.push_str(&format!("  {} = fsub fast float {}, {}\n", diff, b, a));
                            let fma = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = call fast float @llvm.fmuladd.f32(float {}, float {}, float {})\n",
                                fma, diff, t, a
                            ));
                            return (fma, "float".to_string());
                        }
                        _ => {}
                    }
                }

                // 3. Construtores algÃƒÂ©bricos `Some(x)`, `Ok(x)`, `Err(e)` e vetoriais `vec2..quat`
                if (namespace == "self" || namespace == "Option" || namespace == "Result")
                    && matches!(func.as_str(), "Some" | "Ok" | "Err")
                    && args.len() == 1
                {
                    let inner_hint = expected_ty.and_then(|t| {
                        t.strip_prefix("{ i1, ").and_then(|s| s.strip_suffix(" }"))
                    });
                    let (pay_v, pay_t) = Self::lower_expr(out, &args[0], ctx, inner_hint);
                    let val_ty = inner_hint.unwrap_or(&pay_t);
                    let coerced = Self::coerce_scalar(out, ctx, &pay_v, &pay_t, val_ty);
                    let opt_ty = format!("{{ i1, {} }}", val_ty);
                    if func == "Err" {
                        return ("zeroinitializer".to_string(), opt_ty);
                    }
                    let r0 = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = insertvalue {} zeroinitializer, i1 1, 0\n",
                        r0, opt_ty
                    ));
                    let r1 = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = insertvalue {} {}, {} {}, 1\n",
                        r1, opt_ty, r0, val_ty, coerced
                    ));
                    return (r1, opt_ty);
                }

                if namespace == "self"
                    && matches!(func.as_str(), "vec2" | "vec3" | "vec4" | "quat")
                {
                    let vec_ty = format!("%rts_{}_t", func);
                    let mut cur_val = "undef".to_string();
                    for (idx, a) in args.iter().enumerate() {
                        let (av, at) = Self::lower_expr(out, a, ctx, Some("float"));
                        let af = Self::coerce_scalar(out, ctx, &av, &at, "float");
                        let next_val = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = insertvalue {} {}, float {}, {}\n",
                            next_val, vec_ty, cur_val, af, idx
                        ));
                        cur_val = next_val;
                    }
                    return (cur_val, vec_ty);
                }

                // 4. Chamadas FFI `extern "C" fn` (remove argumentos `cap` fantasmas)
                if let Some((cap_mask, ffi_tys, ret_opt)) = ctx.extern_fns.get(func).cloned() {
                    let inout_mask = ctx.fn_inout_masks.get(func).cloned().unwrap_or_default();
                    let mut ffi_args = Vec::new();
                    let mut ffi_idx = 0usize;
                    for (i, a) in args.iter().enumerate() {
                        if cap_mask.get(i).copied().unwrap_or(false) {
                            continue;
                        }
                        if inout_mask.get(i).copied().unwrap_or(false) {
                            let lval_ptr = Self::lower_lvalue_ptr(out, a, ctx)
                                .map(|(p, _)| p)
                                .unwrap_or_else(|| "null".to_string());
                            ffi_args.push(format!("ptr {}", lval_ptr));
                        } else {
                            let exp = ffi_tys.get(ffi_idx).map(|s| s.as_str());
                            let (av, at) = Self::lower_expr(out, a, ctx, exp);
                            let target_t = exp.unwrap_or(&at);
                            let coerced = Self::coerce_scalar(out, ctx, &av, &at, target_t);
                            ffi_args.push(format!("{} {}", target_t, coerced));
                        }
                        ffi_idx += 1;
                    }
                    if let Some(ret_t) = ret_opt {
                        let dst = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = call {} @{}({})\n",
                            dst,
                            ret_t,
                            func,
                            ffi_args.join(", ")
                        ));
                        return (dst, ret_t);
                    } else {
                        out.push_str(&format!(
                            "  call void @{}({})\n",
                            func,
                            ffi_args.join(", ")
                        ));
                        return ("0".to_string(), "i32".to_string());
                    }
                }

                // 5. FunÃƒÂ§ÃƒÂµes do mÃƒÂ³dulo ou mÃƒÂ©todos estÃƒÂ¡ticos `Struct::metodo`
                if ctx.module_fn_names.contains(func) {
                    let param_tys = ctx.fn_param_types.get(func).cloned().unwrap_or_default();
                    let inout_mask = ctx.fn_inout_masks.get(func).cloned().unwrap_or_default();
                    let mut call_args = Vec::new();
                    for (i, a) in args.iter().enumerate() {
                        if inout_mask.get(i).copied().unwrap_or(false) {
                            if let Expr::Ident(arg_name, _) = a {
                                if let Some((slot_ptr, _)) = ctx.var_ptrs.get(arg_name).cloned() {
                                    call_args.push(format!("ptr {}", slot_ptr));
                                    continue;
                                }
                            }
                            if let Expr::Index {
                                receiver, index, ..
                            } = a
                            {
                                if let Expr::Ident(arr_name, _) = receiver.as_ref() {
                                    if let Some(elem_ty) = ctx.slice_elems.get(arr_name).cloned() {
                                        let slice_val = ctx
                                            .param_vals
                                            .get(arr_name)
                                            .map(|(r, _)| r.clone())
                                            .unwrap_or_else(|| format!("%arg_{}", arr_name));
                                        let data_ptr = ctx.next_reg();
                                        out.push_str(&format!(
                                            "  {} = extractvalue %rts_slice_t {}, 0\n",
                                            data_ptr, slice_val
                                        ));
                                        let (idx_v, idx_t) =
                                            Self::lower_expr(out, index, ctx, Some("i64"));
                                        let idx_64 = Self::ensure_i64(out, ctx, &idx_v, &idx_t);
                                        let gep = ctx.next_reg();
                                        out.push_str(&format!(
                                            "  {} = getelementptr inbounds {}, ptr {}, i64 {}\n",
                                            gep, elem_ty, data_ptr, idx_64
                                        ));
                                        call_args.push(format!("ptr {}", gep));
                                        continue;
                                    }
                                }
                            }
                            if let Some((lval_ptr, _)) = Self::lower_lvalue_ptr(out, a, ctx) {
                                call_args.push(format!("ptr {}", lval_ptr));
                                continue;
                            }
                        }
                        let exp = param_tys.get(i).map(|s| s.as_str());
                        let (av, at) = Self::lower_expr(out, a, ctx, exp);
                        let target_t = exp.unwrap_or(&at);
                        let coerced = Self::coerce_scalar(out, ctx, &av, &at, target_t);
                        call_args.push(format!("{} {}", target_t, coerced));
                    }
                    let callee = format!("{}_{}", ctx.mod_prefix, func);
                    if let Some(Some(ret_t)) = ctx.fn_return_types.get(func).cloned() {
                        let dst = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = call {} @{}({})\n",
                            dst,
                            ret_t,
                            callee,
                            call_args.join(", ")
                        ));
                        return (dst, ret_t);
                    } else {
                        out.push_str(&format!(
                            "  call void @{}({})\n",
                            callee,
                            call_args.join(", ")
                        ));
                        return ("0".to_string(), "i32".to_string());
                    }
                }

                ("0".to_string(), "i32".to_string())
            }

            Expr::StructInit {
                struct_name,
                fields,
                ..
            } => {
                let s_ty = format!("%{}_t", struct_name);
                let mut cur_val = "zeroinitializer".to_string();
                for (f_name, f_expr) in fields {
                    if let Some((f_idx, f_ty)) = ctx
                        .struct_field_indices
                        .get(&(struct_name.clone(), f_name.clone()))
                        .cloned()
                    {
                        let (fv, ft) = Self::lower_expr(out, f_expr, ctx, Some(&f_ty));
                        let coerced = Self::coerce_scalar(out, ctx, &fv, &ft, &f_ty);
                        let next_val = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = insertvalue {} {}, {} {}, {}\n",
                            next_val, s_ty, cur_val, f_ty, coerced, f_idx
                        ));
                        cur_val = next_val;
                    }
                }
                (cur_val, s_ty)
            }

            Expr::Cast {
                expr: inner,
                target_type,
                ..
            } => {
                let dst_ty = Self::map_llvm_type(target_type);
                let src_unsigned = Self::is_expr_unsigned(inner, ctx);
                let dst_unsigned = Self::is_unsigned_type_expr(target_type);
                let (in_v, in_t) = Self::lower_expr(out, inner, ctx, None);
                let coerced =
                    Self::coerce_cast_scalar(out, ctx, &in_v, &in_t, &dst_ty, src_unsigned, dst_unsigned);
                (coerced, dst_ty)
            }

            Expr::EnumConstructor {
                enum_name,
                variant,
                payload,
                ..
            } => {
                if payload.is_none() {
                    if let Some(en) = enum_name {
                        let qualified = format!("{}__{}", en, variant);
                        if let Some((lit, ty)) = ctx.const_scalars.get(&qualified).cloned() {
                            return (lit, ty);
                        }
                    }
                    if let Some((lit, ty)) = ctx.const_scalars.get(variant).cloned() {
                        return (lit, ty);
                    }
                }
                if variant == "None" || variant == "Err" {
                    let ty = expected_ty.unwrap_or("{ i1, float }").to_string();
                    return ("zeroinitializer".to_string(), ty);
                }
                if (variant == "Some" || variant == "Ok") && payload.is_some() {
                    let inner_hint = expected_ty.and_then(|t| {
                        t.strip_prefix("{ i1, ").and_then(|s| s.strip_suffix(" }"))
                    });
                    let p = payload.as_ref().unwrap();
                    let (pay_v, pay_t) = Self::lower_expr(out, p, ctx, inner_hint);
                    let val_ty = inner_hint.unwrap_or(&pay_t);
                    let coerced = Self::coerce_scalar(out, ctx, &pay_v, &pay_t, val_ty);
                    let opt_ty = format!("{{ i1, {} }}", val_ty);
                    let r0 = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = insertvalue {} zeroinitializer, i1 1, 0\n",
                        r0, opt_ty
                    ));
                    let r1 = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = insertvalue {} {}, {} {}, 1\n",
                        r1, opt_ty, r0, val_ty, coerced
                    ));
                    return (r1, opt_ty);
                }
                if let Some(p) = payload {
                    Self::lower_expr(out, p, ctx, expected_ty)
                } else {
                    ("0".to_string(), expected_ty.unwrap_or("i32").to_string())
                }
            }

            Expr::TryOp { expr: inner, .. } | Expr::ErrorMapClosure { body: inner, .. } => {
                Self::lower_expr(out, inner, ctx, expected_ty)
            }

            Expr::ArrayLit { .. } => ("zeroinitializer".to_string(), "ptr".to_string()),

            Expr::IfExpr {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                let res_ty = expected_ty
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| Self::infer_llvm_expr_ty(then_branch, ctx));
                let (cond_v, cond_t) = Self::lower_expr(out, cond, ctx, Some("i1"));
                let cond_i1 = Self::ensure_i1(out, ctx, &cond_v, &cond_t);

                if Self::is_pure_select_expr(then_branch) && Self::is_pure_select_expr(else_branch)
                {
                    let (tv, tt) = Self::lower_expr(out, then_branch, ctx, Some(&res_ty));
                    let tc = Self::coerce_scalar(out, ctx, &tv, &tt, &res_ty);
                    let (ev, et) = Self::lower_expr(out, else_branch, ctx, Some(&res_ty));
                    let ec = Self::coerce_scalar(out, ctx, &ev, &et, &res_ty);
                    let res = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = select i1 {}, {} {}, {} {}\n",
                        res, cond_i1, res_ty, tc, res_ty, ec
                    ));
                    return (res, res_ty);
                }

                let align = Self::llvm_align_for_ty(&res_ty);
                let slot = ctx.next_reg();
                ctx.entry_allocas
                    .push_str(&format!("  {} = alloca {}, align 8\n", slot, res_ty));
                let id = ctx.next_label_id();
                let then_lbl = format!("ifexpr.then.{}", id);
                let else_lbl = format!("ifexpr.else.{}", id);
                let end_lbl = format!("ifexpr.end.{}", id);
                out.push_str(&format!(
                    "  br i1 {}, label %{}, label %{}\n",
                    cond_i1, then_lbl, else_lbl
                ));

                out.push_str(&format!("{}:\n", then_lbl));
                ctx.block_terminated = false;
                let (tv, tt) = Self::lower_expr(out, then_branch, ctx, Some(&res_ty));
                let tc = Self::coerce_scalar(out, ctx, &tv, &tt, &res_ty);
                if !ctx.block_terminated {
                    out.push_str(&format!(
                        "  store {} {}, ptr {}, align {}\n",
                        res_ty, tc, slot, align
                    ));
                    out.push_str(&format!("  br label %{}\n", end_lbl));
                }

                out.push_str(&format!("{}:\n", else_lbl));
                ctx.block_terminated = false;
                let (ev, et) = Self::lower_expr(out, else_branch, ctx, Some(&res_ty));
                let ec = Self::coerce_scalar(out, ctx, &ev, &et, &res_ty);
                if !ctx.block_terminated {
                    out.push_str(&format!(
                        "  store {} {}, ptr {}, align {}\n",
                        res_ty, ec, slot, align
                    ));
                    out.push_str(&format!("  br label %{}\n", end_lbl));
                }

                out.push_str(&format!("{}:\n", end_lbl));
                ctx.block_terminated = false;
                let res = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = load {}, ptr {}, align {}\n",
                    res, res_ty, slot, align
                ));
                (res, res_ty)
            }
        }
    }

    fn coerce_scalar(
        out: &mut String,
        ctx: &mut LlvmLoweringCtx,
        val: &str,
        from_ty: &str,
        to_ty: &str,
    ) -> String {
        if from_ty == to_ty {
            return val.to_string();
        }
        let is_from_int = matches!(from_ty, "i8" | "i16" | "i32" | "i64");
        let is_to_int = matches!(to_ty, "i8" | "i16" | "i32" | "i64");
        if from_ty == "i1" && is_to_int {
            let r = ctx.next_reg();
            out.push_str(&format!("  {} = zext i1 {} to {}\n", r, val, to_ty));
            return r;
        }
        if is_from_int && to_ty == "i1" {
            let r = ctx.next_reg();
            out.push_str(&format!("  {} = icmp ne {} {}, 0\n", r, from_ty, val));
            return r;
        }
        if from_ty == "i1" && (to_ty == "float" || to_ty == "double") {
            let r = ctx.next_reg();
            out.push_str(&format!("  {} = uitofp i1 {} to {}\n", r, val, to_ty));
            return r;
        }
        if (from_ty == "float" || from_ty == "double") && to_ty == "i1" {
            let r = ctx.next_reg();
            out.push_str(&format!("  {} = fcmp one {} {}, 0.0\n", r, from_ty, val));
            return r;
        }
        if is_from_int && is_to_int {
            let from_bits: u32 = from_ty[1..].parse().unwrap_or(32);
            let to_bits: u32 = to_ty[1..].parse().unwrap_or(32);
            let r = ctx.next_reg();
            if to_bits > from_bits {
                out.push_str(&format!(
                    "  {} = sext {} {} to {}\n",
                    r, from_ty, val, to_ty
                ));
            } else {
                out.push_str(&format!(
                    "  {} = trunc {} {} to {}\n",
                    r, from_ty, val, to_ty
                ));
            }
            return r;
        }
        if is_from_int && (to_ty == "float" || to_ty == "double") {
            let r = ctx.next_reg();
            out.push_str(&format!(
                "  {} = sitofp {} {} to {}\n",
                r, from_ty, val, to_ty
            ));
            return r;
        }
        if (from_ty == "float" || from_ty == "double") && is_to_int {
            let r = ctx.next_reg();
            out.push_str(&format!(
                "  {} = fptosi {} {} to {}\n",
                r, from_ty, val, to_ty
            ));
            return r;
        }
        if from_ty == "float" && to_ty == "double" {
            let r = ctx.next_reg();
            out.push_str(&format!("  {} = fpext float {} to double\n", r, val));
            return r;
        }
        if from_ty == "double" && to_ty == "float" {
            let r = ctx.next_reg();
            out.push_str(&format!("  {} = fptrunc double {} to float\n", r, val));
            return r;
        }
        if from_ty == "float" && to_ty.starts_with("%rts_") {
            let r = ctx.next_reg();
            out.push_str(&format!(
                "  {} = insertvalue {} zeroinitializer, float {}, 0\n",
                r, to_ty, val
            ));
            return r;
        }
        if from_ty.starts_with("%rts_") && to_ty == "float" {
            let r = ctx.next_reg();
            out.push_str(&format!(
                "  {} = extractvalue {} {}, 0\n",
                r, from_ty, val
            ));
            return r;
        }
        val.to_string()
    }

    fn llvm_align_for_ty(ty: &str) -> u32 {
        match ty {
            "i1" | "i8" => 1,
            "i16" => 2,
            "i64" | "double" | "ptr" | "%rts_slice_t" | "%rts_arena_t" => 8,
            _ => 4,
        }
    }

    fn resolve_slice_value_and_elem(
        out: &mut String,
        expr: &Expr,
        ctx: &mut LlvmLoweringCtx,
    ) -> Option<(String, String)> {
        match expr {
            Expr::Ident(name, _) => {
                let elem_ty = ctx.slice_elems.get(name)?.clone();
                if let Some((reg, _)) = ctx.param_vals.get(name) {
                    return Some((reg.clone(), elem_ty));
                }
                if let Some((slot, ty)) = ctx.var_ptrs.get(name).cloned() {
                    if ty == "%rts_slice_t" {
                        let loaded = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = load %rts_slice_t, ptr {}, align 8\n",
                            loaded, slot
                        ));
                        return Some((loaded, elem_ty));
                    }
                }
                Some((format!("%arg_{}", name), elem_ty))
            }
            Expr::FieldAccess {
                receiver, field, ..
            } => {
                if let Some((rec_ptr, rec_ty)) = Self::lower_lvalue_ptr(out, receiver, ctx) {
                    if rec_ty.starts_with('%') && rec_ty.ends_with("_t") {
                        let s_name = &rec_ty[1..rec_ty.len() - 2];
                        if let (Some(elem_ty), Some((f_idx, _))) = (
                            ctx.struct_field_slice_elems
                                .get(&(s_name.to_string(), field.clone()))
                                .cloned(),
                            ctx.struct_field_indices
                                .get(&(s_name.to_string(), field.clone()))
                                .cloned(),
                        ) {
                            let gep = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 {}\n",
                                gep, rec_ty, rec_ptr, f_idx
                            ));
                            let loaded = ctx.next_reg();
                            out.push_str(&format!(
                                "  {} = load %rts_slice_t, ptr {}, align 8\n",
                                loaded, gep
                            ));
                            return Some((loaded, elem_ty));
                        }
                    }
                }
                let (rec_val, rec_ty) = Self::lower_expr(out, receiver, ctx, None);
                if rec_ty.starts_with('%') && rec_ty.ends_with("_t") {
                    let s_name = &rec_ty[1..rec_ty.len() - 2];
                    if let (Some(elem_ty), Some((f_idx, _))) = (
                        ctx.struct_field_slice_elems
                            .get(&(s_name.to_string(), field.clone()))
                            .cloned(),
                        ctx.struct_field_indices
                            .get(&(s_name.to_string(), field.clone()))
                            .cloned(),
                    ) {
                        let ext = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = extractvalue {} {}, {}\n",
                            ext, rec_ty, rec_val, f_idx
                        ));
                        return Some((ext, elem_ty));
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn ensure_i64(out: &mut String, ctx: &mut LlvmLoweringCtx, val: &str, ty: &str) -> String {
        Self::coerce_scalar(out, ctx, val, ty, "i64")
    }

    fn ensure_i1(out: &mut String, ctx: &mut LlvmLoweringCtx, val: &str, ty: &str) -> String {
        if ty == "i1" {
            return val.to_string();
        }
        let r = ctx.next_reg();
        out.push_str(&format!("  {} = icmp ne {} {}, 0\n", r, ty, val));
        r
    }

    fn format_llvm_float(v: f64, llvm_ty: &str) -> String {
        let exact_f32 = (v as f32) as f64;
        if exact_f32 == v && (v * 2.0).fract() == 0.0 {
            return format!("{:.1}", v);
        }
        let bits = if llvm_ty == "double" {
            v.to_bits()
        } else {
            exact_f32.to_bits()
        };
        format!("0x{:016X}", bits)
    }

    /// Converte sequÃƒÂªncias de escape preservadas pelo lexer `.rts` em bytes UTF-8 reais para o pool LLVM.
    fn unescape_rts_string(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('\'') => out.push('\''),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('0') => out.push('\0'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    fn escape_llvm_string(s: &str) -> String {
        let mut out = String::new();
        for b in s.bytes() {
            if (0x20..=0x7E).contains(&b) && b != b'"' && b != b'\\' {
                out.push(b as char);
            } else {
                out.push_str(&format!("\\{:02X}", b));
            }
        }
        out
    }

    fn map_param_llvm_type(p: &FnParam) -> String {
        if p.is_inout {
            "ptr".to_string()
        } else if p.is_cap {
            if let Some(cap) = &p.capability {
                if matches!(cap.kind, CapabilityKind::MutSlice | CapabilityKind::ReadSlice) {
                    return "%rts_slice_t".to_string();
                }
            }
            "ptr".to_string()
        } else {
            Self::map_llvm_type(&p.ty)
        }
    }

    pub fn map_llvm_type(ty: &TypeExpr) -> String {
        match ty {
            TypeExpr::Primitive(p) => match p {
                PrimitiveType::I8 | PrimitiveType::U8 => "i8".to_string(),
                PrimitiveType::I16 | PrimitiveType::U16 => "i16".to_string(),
                PrimitiveType::I32 | PrimitiveType::U32 | PrimitiveType::Fix32 => "i32".to_string(),
                PrimitiveType::I64 | PrimitiveType::U64 | PrimitiveType::Usize => "i64".to_string(),
                PrimitiveType::F32 => "float".to_string(),
                PrimitiveType::F64 => "double".to_string(),
                PrimitiveType::Bool => "i1".to_string(),
                PrimitiveType::Str => "ptr".to_string(),
                PrimitiveType::StrView => "{ ptr, i64 }".to_string(),
                PrimitiveType::String => "{ ptr, i64, i64 }".to_string(),
                PrimitiveType::Str64 => "%rts_str64_t".to_string(),
                PrimitiveType::Str128 => "%rts_str128_t".to_string(),
                PrimitiveType::Str256 => "%rts_str256_t".to_string(),
            },
            TypeExpr::Math(m) => match m {
                MathType::Vec2 => "%rts_vec2_t".to_string(),
                MathType::Vec3 => "%rts_vec3_t".to_string(),
                MathType::Vec4 => "%rts_vec4_t".to_string(),
                MathType::Quat => "%rts_quat_t".to_string(),
                MathType::Mat3 => "[9 x float]".to_string(),
                MathType::Mat4 => "[16 x float]".to_string(),
            },
            TypeExpr::Array(inner, len) => {
                format!("[{} x {}]", len, Self::map_llvm_type(inner))
            }
            TypeExpr::Handle(_) => "i64".to_string(),
            TypeExpr::RawPtr { .. } | TypeExpr::FnPtr { .. } => "ptr".to_string(),
            TypeExpr::Option(inner) => {
                format!("{{ i1, {} }}", Self::map_llvm_type(inner))
            }
            TypeExpr::Result(ok, _) => {
                format!("{{ i1, {} }}", Self::map_llvm_type(ok))
            }
            TypeExpr::Capability(cap) => {
                if matches!(cap.kind, CapabilityKind::MutSlice | CapabilityKind::ReadSlice) {
                    "%rts_slice_t".to_string()
                } else {
                    "ptr".to_string()
                }
            }
            TypeExpr::Named { name, .. } => format!("%{}_t", name),
        }
    }

    fn fixed_str_cap_from_ll_ty(ll_ty: &str) -> Option<u32> {
        match ll_ty {
            "%rts_str64_t" => Some(64),
            "%rts_str128_t" => Some(128),
            "%rts_str256_t" => Some(256),
            _ => None,
        }
    }

    fn lower_lvalue_ptr(
        out: &mut String,
        expr: &Expr,
        ctx: &mut LlvmLoweringCtx,
    ) -> Option<(String, String)> {
        match expr {
            Expr::Ident(name, _) => ctx.var_ptrs.get(name).cloned(),
            Expr::FieldAccess {
                receiver, field, ..
            } => {
                let (rec_ptr, rec_ty) = Self::lower_lvalue_ptr(out, receiver, ctx)?;
                if rec_ty.starts_with('%') && rec_ty.ends_with("_t") {
                    let s_name = &rec_ty[1..rec_ty.len() - 2];
                    if let Some((f_idx, f_ty)) = ctx
                        .struct_field_indices
                        .get(&(s_name.to_string(), field.clone()))
                        .cloned()
                    {
                        let gep = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 {}\n",
                            gep, rec_ty, rec_ptr, f_idx
                        ));
                        return Some((gep, f_ty));
                    }
                }
                None
            }
            Expr::Index {
                receiver, index, ..
            } => {
                if let Some((slice_val, elem_ty)) =
                    Self::resolve_slice_value_and_elem(out, receiver, ctx)
                {
                    let data_ptr = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = extractvalue %rts_slice_t {}, 0\n",
                        data_ptr, slice_val
                    ));
                    let (idx_v, idx_t) = Self::lower_expr(out, index, ctx, Some("i64"));
                    let idx64 = Self::coerce_scalar(out, ctx, &idx_v, &idx_t, "i64");
                    let gep = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = getelementptr inbounds {}, ptr {}, i64 {}\n",
                        gep, elem_ty, data_ptr, idx64
                    ));
                    return Some((gep, elem_ty));
                }
                let (arr_ptr, arr_ty) = Self::lower_lvalue_ptr(out, receiver, ctx)?;
                if arr_ty.starts_with('[') && arr_ty.ends_with(']') {
                    let inner = &arr_ty[1..arr_ty.len() - 1];
                    if let Some((_, elem_ty)) = inner.split_once(" x ") {
                        let (idx_v, idx_t) = Self::lower_expr(out, index, ctx, Some("i64"));
                        let idx64 = Self::coerce_scalar(out, ctx, &idx_v, &idx_t, "i64");
                        let gep = ctx.next_reg();
                        out.push_str(&format!(
                            "  {} = getelementptr inbounds {}, ptr {}, i64 0, i64 {}\n",
                            gep, arr_ty, arr_ptr, idx64
                        ));
                        return Some((gep, elem_ty.to_string()));
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn emit_fixed_string_helpers(out: &mut String) {
        out.push_str(
            r#"; Zero-heap fixed string runtime helpers (`str64`, `str128`, `str256`)
@.str.fs_str = private unnamed_addr constant [3 x i8] c"%s\00", align 1
@.str.fs_u32 = private unnamed_addr constant [3 x i8] c"%u\00", align 1
@.str.fs_u64 = private unnamed_addr constant [5 x i8] c"%llu\00", align 1
@.str.fs_i32 = private unnamed_addr constant [3 x i8] c"%d\00", align 1
@.str.fs_hex = private unnamed_addr constant [7 x i8] c"0x%08X\00", align 1
@.str.fs_f32 = private unnamed_addr constant [5 x i8] c"%.*f\00", align 1

define internal void @__rts_fixed_str_clear(ptr %fs) #0 {
entry:
  store i32 0, ptr %fs, align 4
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  store i8 0, ptr %buf, align 1
  ret void
}

define internal i64 @__rts_str_len(ptr %s) #0 {
entry:
  %is_null = icmp eq ptr %s, null
  br i1 %is_null, label %ret0, label %calc
calc:
  %ln = call i64 @strlen(ptr %s)
  ret i64 %ln
ret0:
  ret i64 0
}

define internal i8 @__rts_str_byte_at(ptr %s, i64 %idx) #0 {
entry:
  %is_null = icmp eq ptr %s, null
  %neg = icmp slt i64 %idx, 0
  %bad = or i1 %is_null, %neg
  br i1 %bad, label %ret0, label %chk
chk:
  %ln = call i64 @strlen(ptr %s)
  %in_rng = icmp ult i64 %idx, %ln
  br i1 %in_rng, label %rd, label %ret0
rd:
  %ep = getelementptr inbounds i8, ptr %s, i64 %idx
  %v = load i8, ptr %ep, align 1
  ret i8 %v
ret0:
  ret i8 0
}

define internal void @__rts_fixed_str_commit(ptr %fs, i32 %cap, i32 %cur_len, i32 %w) #0 {
entry:
  %ok = icmp sgt i32 %w, 0
  br i1 %ok, label %upd, label %done
upd:
  %cap_m1 = sub i32 %cap, 1
  %max_add = sub i32 %cap_m1, %cur_len
  %trunc = icmp sge i32 %w, %max_add
  %add = select i1 %trunc, i32 %max_add, i32 %w
  %new_len = add i32 %cur_len, %add
  store i32 %new_len, ptr %fs, align 4
  br label %done
done:
  ret void
}

define internal void @__rts_fixed_str_push_cstr(ptr %fs, i32 %cap, ptr %src) #0 {
entry:
  %is_null = icmp eq ptr %src, null
  br i1 %is_null, label %done, label %chk
chk:
  %cur_len = load i32, ptr %fs, align 4
  %cap_m1 = sub i32 %cap, 1
  %has_space = icmp ult i32 %cur_len, %cap_m1
  br i1 %has_space, label %write, label %done
write:
  %rem = sub i32 %cap, %cur_len
  %rem64 = zext i32 %rem to i64
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  %cur64 = zext i32 %cur_len to i64
  %dst = getelementptr inbounds i8, ptr %buf, i64 %cur64
  %w = call i32 (ptr, i64, ptr, ...) @snprintf(ptr %dst, i64 %rem64, ptr @.str.fs_str, ptr %src)
  call void @__rts_fixed_str_commit(ptr %fs, i32 %cap, i32 %cur_len, i32 %w)
  br label %done
done:
  ret void
}

define internal void @__rts_fixed_str_push_u32(ptr %fs, i32 %cap, i32 %v) #0 {
entry:
  %cur_len = load i32, ptr %fs, align 4
  %cap_m1 = sub i32 %cap, 1
  %has_space = icmp ult i32 %cur_len, %cap_m1
  br i1 %has_space, label %write, label %done
write:
  %rem = sub i32 %cap, %cur_len
  %rem64 = zext i32 %rem to i64
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  %cur64 = zext i32 %cur_len to i64
  %dst = getelementptr inbounds i8, ptr %buf, i64 %cur64
  %w = call i32 (ptr, i64, ptr, ...) @snprintf(ptr %dst, i64 %rem64, ptr @.str.fs_u32, i32 %v)
  call void @__rts_fixed_str_commit(ptr %fs, i32 %cap, i32 %cur_len, i32 %w)
  br label %done
done:
  ret void
}

define internal void @__rts_fixed_str_push_u64(ptr %fs, i32 %cap, i64 %v) #0 {
entry:
  %cur_len = load i32, ptr %fs, align 4
  %cap_m1 = sub i32 %cap, 1
  %has_space = icmp ult i32 %cur_len, %cap_m1
  br i1 %has_space, label %write, label %done
write:
  %rem = sub i32 %cap, %cur_len
  %rem64 = zext i32 %rem to i64
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  %cur64 = zext i32 %cur_len to i64
  %dst = getelementptr inbounds i8, ptr %buf, i64 %cur64
  %w = call i32 (ptr, i64, ptr, ...) @snprintf(ptr %dst, i64 %rem64, ptr @.str.fs_u64, i64 %v)
  call void @__rts_fixed_str_commit(ptr %fs, i32 %cap, i32 %cur_len, i32 %w)
  br label %done
done:
  ret void
}

define internal void @__rts_fixed_str_push_i32(ptr %fs, i32 %cap, i32 %v) #0 {
entry:
  %cur_len = load i32, ptr %fs, align 4
  %cap_m1 = sub i32 %cap, 1
  %has_space = icmp ult i32 %cur_len, %cap_m1
  br i1 %has_space, label %write, label %done
write:
  %rem = sub i32 %cap, %cur_len
  %rem64 = zext i32 %rem to i64
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  %cur64 = zext i32 %cur_len to i64
  %dst = getelementptr inbounds i8, ptr %buf, i64 %cur64
  %w = call i32 (ptr, i64, ptr, ...) @snprintf(ptr %dst, i64 %rem64, ptr @.str.fs_i32, i32 %v)
  call void @__rts_fixed_str_commit(ptr %fs, i32 %cap, i32 %cur_len, i32 %w)
  br label %done
done:
  ret void
}

define internal void @__rts_fixed_str_push_hex(ptr %fs, i32 %cap, i32 %v) #0 {
entry:
  %cur_len = load i32, ptr %fs, align 4
  %cap_m1 = sub i32 %cap, 1
  %has_space = icmp ult i32 %cur_len, %cap_m1
  br i1 %has_space, label %write, label %done
write:
  %rem = sub i32 %cap, %cur_len
  %rem64 = zext i32 %rem to i64
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  %cur64 = zext i32 %cur_len to i64
  %dst = getelementptr inbounds i8, ptr %buf, i64 %cur64
  %w = call i32 (ptr, i64, ptr, ...) @snprintf(ptr %dst, i64 %rem64, ptr @.str.fs_hex, i32 %v)
  call void @__rts_fixed_str_commit(ptr %fs, i32 %cap, i32 %cur_len, i32 %w)
  br label %done
done:
  ret void
}

define internal void @__rts_fixed_str_push_byte(ptr %fs, i32 %cap, i8 %ch) #0 {
entry:
  %cur_len = load i32, ptr %fs, align 4
  %cap_m1 = sub i32 %cap, 1
  %has_space = icmp ult i32 %cur_len, %cap_m1
  br i1 %has_space, label %write, label %done
write:
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  %cur64 = zext i32 %cur_len to i64
  %dst = getelementptr inbounds i8, ptr %buf, i64 %cur64
  store i8 %ch, ptr %dst, align 1
  %next_len = add i32 %cur_len, 1
  %next64 = zext i32 %next_len to i64
  %nul = getelementptr inbounds i8, ptr %buf, i64 %next64
  store i8 0, ptr %nul, align 1
  store i32 %next_len, ptr %fs, align 4
  br label %done
done:
  ret void
}

define internal void @__rts_fixed_str_push_f32(ptr %fs, i32 %cap, float %v, i32 %dec) #0 {
entry:
  %cur_len = load i32, ptr %fs, align 4
  %cap_m1 = sub i32 %cap, 1
  %has_space = icmp ult i32 %cur_len, %cap_m1
  br i1 %has_space, label %write, label %done
write:
  %neg = icmp slt i32 %dec, 0
  %d0 = select i1 %neg, i32 0, i32 %dec
  %over = icmp sgt i32 %d0, 6
  %d = select i1 %over, i32 6, i32 %d0
  %rem = sub i32 %cap, %cur_len
  %rem64 = zext i32 %rem to i64
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  %cur64 = zext i32 %cur_len to i64
  %dst = getelementptr inbounds i8, ptr %buf, i64 %cur64
  %dbl = fpext float %v to double
  %w = call i32 (ptr, i64, ptr, ...) @snprintf(ptr %dst, i64 %rem64, ptr @.str.fs_f32, i32 %d, double %dbl)
  call void @__rts_fixed_str_commit(ptr %fs, i32 %cap, i32 %cur_len, i32 %w)
  br label %done
done:
  ret void
}

"#,
        );
    }

    fn emit_baremetal_isr_trampoline(
        out: &mut String,
        f: &FnDecl,
        fn_sym: &str,
        mod_name: &str,
        arch: BaremetalArch,
    ) {
        let isr_sym = format!("__rts_isr_{}_{}", mod_name, f.name);
        let frame_param = f.params.first();
        let frame_ty = frame_param
            .map(|p| Self::map_param_llvm_type(p))
            .unwrap_or_else(|| "%InterruptFrame_t".to_string());
        let has_err_code = f.params.get(1).map_or(false, |p| {
            !p.is_cap
                && !p.is_inout
                && matches!(
                    Self::map_param_llvm_type(p).as_str(),
                    "i64" | "i32" | "i16" | "i8"
                )
        });

        let mut call_args = Vec::new();
        let mut body = String::new();
        let mut r_idx = 0usize;

        for (idx, p) in f.params.iter().enumerate() {
            if idx == 0 && !p.is_cap && frame_ty.starts_with('%') {
                if arch == BaremetalArch::X86_64 {
                    let r = format!("%fval_{}", r_idx);
                    r_idx += 1;
                    body.push_str(&format!(
                        "  {} = load {}, ptr %hw_frame, align 8\n",
                        r, frame_ty
                    ));
                    call_args.push(format!("{} {}", frame_ty, r));
                } else {
                    call_args.push(format!("{} zeroinitializer", frame_ty));
                }
            } else if idx == 1 && has_err_code {
                let p_ty = Self::map_param_llvm_type(p);
                if arch == BaremetalArch::X86_64 {
                    if p_ty == "i64" {
                        call_args.push("i64 %hw_err".to_string());
                    } else {
                        let r = format!("%err_{}", r_idx);
                        r_idx += 1;
                        body.push_str(&format!("  {} = trunc i64 %hw_err to {}\n", r, p_ty));
                        call_args.push(format!("{} {}", p_ty, r));
                    }
                } else {
                    call_args.push(format!("{} 0", p_ty));
                }
            } else if let Some(cap) = &p.capability {
                match (&cap.kind, &cap.generic_arg) {
                    (CapabilityKind::MutColumn, Some(CapGenericArg::TypeName(t)))
                    | (CapabilityKind::ReadColumn, Some(CapGenericArg::TypeName(t))) => {
                        let r = format!("%col_{}", r_idx);
                        r_idx += 1;
                        body.push_str(&format!(
                            "  {} = load ptr, ptr @__rts_global_soa_col_{}, align 8\n",
                            r, t
                        ));
                        call_args.push(format!("ptr {}", r));
                    }
                    (CapabilityKind::Framebuffer, _) => {
                        call_args.push("ptr @__rts_global_fb".to_string());
                    }
                    (CapabilityKind::MutSlice, _) | (CapabilityKind::ReadSlice, _) => {
                        call_args.push("%rts_slice_t zeroinitializer".to_string());
                    }
                    _ => {
                        call_args.push("ptr null".to_string());
                    }
                }
            } else {
                let p_ty = Self::map_param_llvm_type(p);
                if p_ty.starts_with('%') || p_ty.starts_with('{') || p_ty.starts_with('[') {
                    call_args.push(format!("{} zeroinitializer", p_ty));
                } else if p_ty == "ptr" {
                    call_args.push("ptr null".to_string());
                } else {
                    call_args.push(format!("{} 0", p_ty));
                }
            }
        }

        if arch == BaremetalArch::X86_64 {
            let sig = if frame_ty.starts_with('%') {
                if has_err_code {
                    format!("ptr byval({}) %hw_frame, i64 %hw_err", frame_ty)
                } else {
                    format!("ptr byval({}) %hw_frame", frame_ty)
                }
            } else {
                "ptr byval(i64) %hw_frame".to_string()
            };
            out.push_str(&format!(
                "define x86_intrcc void @{}({}) #0 {{\nentry:\n{}  call void @{}({})\n  ret void\n}}\n\n",
                isr_sym,
                sig,
                body,
                fn_sym,
                call_args.join(", ")
            ));
        } else {
            out.push_str(&format!(
                "define dso_local void @{}() #0 {{\nentry:\n{}  call void @{}({})\n  ret void\n}}\n\n",
                isr_sym,
                body,
                fn_sym,
                call_args.join(", ")
            ));
        }
    }

    fn collect_preempt_handler_syms_in_stmts(
        stmts: &[Stmt],
        mod_name: &str,
        out: &mut HashMap<String, String>,
    ) {
        for s in stmts {
            match s {
                Stmt::Let { value, .. } | Stmt::ExprStmt { expr: value, .. } => {
                    Self::collect_preempt_handler_syms_in_expr(value, mod_name, out);
                }
                Stmt::Assign { target, value, .. } => {
                    Self::collect_preempt_handler_syms_in_expr(target, mod_name, out);
                    Self::collect_preempt_handler_syms_in_expr(value, mod_name, out);
                }
                Stmt::If {
                    condition,
                    then_branch,
                    else_branch,
                    ..
                } => {
                    Self::collect_preempt_handler_syms_in_expr(condition, mod_name, out);
                    Self::collect_preempt_handler_syms_in_stmts(then_branch, mod_name, out);
                    if let Some(eb) = else_branch {
                        Self::collect_preempt_handler_syms_in_stmts(eb, mod_name, out);
                    }
                }
                Stmt::Match { expr, arms, .. } => {
                    Self::collect_preempt_handler_syms_in_expr(expr, mod_name, out);
                    for arm in arms {
                        Self::collect_preempt_handler_syms_in_stmts(&arm.body, mod_name, out);
                    }
                }
                Stmt::ForRange {
                    start, end, body, ..
                } => {
                    Self::collect_preempt_handler_syms_in_expr(start, mod_name, out);
                    Self::collect_preempt_handler_syms_in_expr(end, mod_name, out);
                    Self::collect_preempt_handler_syms_in_stmts(body, mod_name, out);
                }
                Stmt::While {
                    condition, body, ..
                } => {
                    Self::collect_preempt_handler_syms_in_expr(condition, mod_name, out);
                    Self::collect_preempt_handler_syms_in_stmts(body, mod_name, out);
                }
                Stmt::Return { value: Some(v), .. } => {
                    Self::collect_preempt_handler_syms_in_expr(v, mod_name, out);
                }
                Stmt::Return { value: None, .. } | Stmt::Break { .. } | Stmt::Continue { .. } => {
                }
            }
        }
    }

    fn collect_preempt_handler_syms_in_expr(
        expr: &Expr,
        mod_name: &str,
        out: &mut HashMap<String, String>,
    ) {
        match expr {
            Expr::MethodCall {
                receiver,
                method,
                args,
                ..
            } => {
                if method == "register_preempt_handler" && args.len() == 2 {
                    if let Expr::Ident(fname, _) = &args[1] {
                        out.insert(
                            fname.clone(),
                            format!("@__rts_preempt_isr_{}_{}", mod_name, fname),
                        );
                    }
                }
                Self::collect_preempt_handler_syms_in_expr(receiver, mod_name, out);
                for a in args {
                    Self::collect_preempt_handler_syms_in_expr(a, mod_name, out);
                }
            }
            Expr::StaticCall { args, .. } | Expr::ArrayLit { elements: args, .. } => {
                for a in args {
                    Self::collect_preempt_handler_syms_in_expr(a, mod_name, out);
                }
            }
            Expr::Binary { left, right, .. } => {
                Self::collect_preempt_handler_syms_in_expr(left, mod_name, out);
                Self::collect_preempt_handler_syms_in_expr(right, mod_name, out);
            }
            Expr::Unary { expr: inner, .. }
            | Expr::Cast { expr: inner, .. }
            | Expr::FieldAccess { receiver: inner, .. }
            | Expr::TryOp { expr: inner, .. } => {
                Self::collect_preempt_handler_syms_in_expr(inner, mod_name, out);
            }
            Expr::Index { receiver, index, .. } => {
                Self::collect_preempt_handler_syms_in_expr(receiver, mod_name, out);
                Self::collect_preempt_handler_syms_in_expr(index, mod_name, out);
            }
            Expr::StructInit { fields, .. } => {
                for (_, val) in fields {
                    Self::collect_preempt_handler_syms_in_expr(val, mod_name, out);
                }
            }
            Expr::IfExpr {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                Self::collect_preempt_handler_syms_in_expr(cond, mod_name, out);
                Self::collect_preempt_handler_syms_in_expr(then_branch, mod_name, out);
                Self::collect_preempt_handler_syms_in_expr(else_branch, mod_name, out);
            }
            _ => {}
        }
    }

    fn emit_baremetal_preempt_trampoline(
        out: &mut String,
        f: &FnDecl,
        fn_sym: &str,
        mod_name: &str,
        arch: BaremetalArch,
    ) {
        let isr_sym = format!("__rts_preempt_isr_{}_{}", mod_name, f.name);
        let tramp_sym = format!("__rts_preempt_tramp_{}_{}", mod_name, f.name);
        let mut body = String::new();
        let mut call_args = Vec::new();
        let mut r_idx = 0usize;
        let mut used_rsp_arg = false;

        for p in &f.params {
            if let Some(cap) = &p.capability {
                match (&cap.kind, &cap.generic_arg) {
                    (CapabilityKind::ScopedArena(ArenaScope::Static), _) => {
                        call_args.push("ptr @__rts_static_arena_hdr".to_string());
                    }
                    (CapabilityKind::Framebuffer, _) => {
                        call_args.push("ptr @__rts_global_fb".to_string());
                    }
                    (CapabilityKind::MutColumn, Some(CapGenericArg::TypeName(t)))
                    | (CapabilityKind::ReadColumn, Some(CapGenericArg::TypeName(t))) => {
                        let r = format!("%pcol_{}", r_idx);
                        r_idx += 1;
                        body.push_str(&format!(
                            "  {} = load ptr, ptr @__rts_global_soa_col_{}, align 8\n",
                            r, t
                        ));
                        call_args.push(format!("ptr {}", r));
                    }
                    (CapabilityKind::MutSlice, _) | (CapabilityKind::ReadSlice, _) => {
                        call_args.push("%rts_slice_t zeroinitializer".to_string());
                    }
                    _ => {
                        call_args.push("ptr null".to_string());
                    }
                }
            } else {
                let p_ty = Self::map_param_llvm_type(p);
                if !used_rsp_arg && p_ty == "i64" {
                    used_rsp_arg = true;
                    call_args.push("i64 %cur_rsp".to_string());
                } else if p_ty.starts_with('%') || p_ty.starts_with('{') || p_ty.starts_with('[') {
                    call_args.push(format!("{} zeroinitializer", p_ty));
                } else if p_ty == "ptr" {
                    call_args.push("ptr null".to_string());
                } else {
                    call_args.push(format!("{} 0", p_ty));
                }
            }
        }

        let ret_sig = f
            .return_type
            .as_ref()
            .map(Self::map_llvm_type)
            .unwrap_or_else(|| "void".to_string());
        if ret_sig == "i64" {
            body.push_str(&format!(
                "  %next_rsp = call i64 @{}({})\n  ret i64 %next_rsp\n",
                fn_sym,
                call_args.join(", ")
            ));
        } else if ret_sig == "void" {
            body.push_str(&format!(
                "  call void @{}({})\n  ret i64 %cur_rsp\n",
                fn_sym,
                call_args.join(", ")
            ));
        } else {
            body.push_str(&format!(
                "  %_pres = call {} @{}({})\n  ret i64 %cur_rsp\n",
                ret_sig,
                fn_sym,
                call_args.join(", ")
            ));
        }

        out.push_str(&format!(
            "define dso_local i64 @{}(i64 %cur_rsp) #0 {{\nentry:\n{}}}\n\n",
            tramp_sym, body
        ));

        if arch == BaremetalArch::X86_64 {
            out.push_str(&format!(
                "define internal void @{}() #1 {{\nentry:\n\
  call void asm sideeffect \"pushq %rax\\0Apushq %rbx\\0Apushq %rcx\\0Apushq %rdx\\0Apushq %rsi\\0Apushq %rdi\\0Apushq %rbp\\0Apushq %r8\\0Apushq %r9\\0Apushq %r10\\0Apushq %r11\\0Apushq %r12\\0Apushq %r13\\0Apushq %r14\\0Apushq %r15\\0Amovq %rsp, %rdi\\0Aandq $$-16, %rsp\\0Acallq {tramp}\\0Amovq %rax, %rsp\\0Apopq %r15\\0Apopq %r14\\0Apopq %r13\\0Apopq %r12\\0Apopq %r11\\0Apopq %r10\\0Apopq %r9\\0Apopq %r8\\0Apopq %rbp\\0Apopq %rdi\\0Apopq %rsi\\0Apopq %rdx\\0Apopq %rcx\\0Apopq %rbx\\0Apopq %rax\\0Airetq\", \"\"()\n\
  unreachable\n}}\n\n",
                isr_sym,
                tramp = tramp_sym
            ));
        } else {
            out.push_str(&format!(
                "define internal void @{}() #0 {{\nentry:\n  %r = call i64 @{}(i64 0)\n  ret void\n}}\n\n",
                isr_sym, tramp_sym
            ));
        }
    }

    fn collect_task_entry_syms_in_stmts(
        stmts: &[Stmt],
        mod_name: &str,
        out: &mut HashMap<String, String>,
    ) {
        for s in stmts {
            match s {
                Stmt::Let { value, .. } | Stmt::ExprStmt { expr: value, .. } => {
                    Self::collect_task_entry_syms_in_expr(value, mod_name, out);
                }
                Stmt::Assign { target, value, .. } => {
                    Self::collect_task_entry_syms_in_expr(target, mod_name, out);
                    Self::collect_task_entry_syms_in_expr(value, mod_name, out);
                }
                Stmt::If {
                    condition,
                    then_branch,
                    else_branch,
                    ..
                } => {
                    Self::collect_task_entry_syms_in_expr(condition, mod_name, out);
                    Self::collect_task_entry_syms_in_stmts(then_branch, mod_name, out);
                    if let Some(eb) = else_branch {
                        Self::collect_task_entry_syms_in_stmts(eb, mod_name, out);
                    }
                }
                Stmt::Match { expr, arms, .. } => {
                    Self::collect_task_entry_syms_in_expr(expr, mod_name, out);
                    for arm in arms {
                        Self::collect_task_entry_syms_in_stmts(&arm.body, mod_name, out);
                    }
                }
                Stmt::ForRange {
                    start, end, body, ..
                } => {
                    Self::collect_task_entry_syms_in_expr(start, mod_name, out);
                    Self::collect_task_entry_syms_in_expr(end, mod_name, out);
                    Self::collect_task_entry_syms_in_stmts(body, mod_name, out);
                }
                Stmt::While {
                    condition, body, ..
                } => {
                    Self::collect_task_entry_syms_in_expr(condition, mod_name, out);
                    Self::collect_task_entry_syms_in_stmts(body, mod_name, out);
                }
                Stmt::Return { value: Some(v), .. } => {
                    Self::collect_task_entry_syms_in_expr(v, mod_name, out);
                }
                Stmt::Return { value: None, .. } | Stmt::Break { .. } | Stmt::Continue { .. } => {
                }
            }
        }
    }

    fn collect_task_entry_syms_in_expr(
        expr: &Expr,
        mod_name: &str,
        out: &mut HashMap<String, String>,
    ) {
        match expr {
            Expr::MethodCall {
                receiver,
                method,
                args,
                ..
            } => {
                if method == "prepare_task_stack" && args.len() == 3 {
                    if let Expr::Ident(fname, _) = &args[2] {
                        out.insert(
                            fname.clone(),
                            format!("@__rts_task_entry_{}_{}", mod_name, fname),
                        );
                    }
                }
                Self::collect_task_entry_syms_in_expr(receiver, mod_name, out);
                for a in args {
                    Self::collect_task_entry_syms_in_expr(a, mod_name, out);
                }
            }
            Expr::StaticCall { args, .. } | Expr::ArrayLit { elements: args, .. } => {
                for a in args {
                    Self::collect_task_entry_syms_in_expr(a, mod_name, out);
                }
            }
            Expr::Binary { left, right, .. } => {
                Self::collect_task_entry_syms_in_expr(left, mod_name, out);
                Self::collect_task_entry_syms_in_expr(right, mod_name, out);
            }
            Expr::Unary { expr: inner, .. }
            | Expr::Cast { expr: inner, .. }
            | Expr::FieldAccess { receiver: inner, .. }
            | Expr::TryOp { expr: inner, .. } => {
                Self::collect_task_entry_syms_in_expr(inner, mod_name, out);
            }
            Expr::Index { receiver, index, .. } => {
                Self::collect_task_entry_syms_in_expr(receiver, mod_name, out);
                Self::collect_task_entry_syms_in_expr(index, mod_name, out);
            }
            Expr::StructInit { fields, .. } => {
                for (_, val) in fields {
                    Self::collect_task_entry_syms_in_expr(val, mod_name, out);
                }
            }
            Expr::IfExpr {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                Self::collect_task_entry_syms_in_expr(cond, mod_name, out);
                Self::collect_task_entry_syms_in_expr(then_branch, mod_name, out);
                Self::collect_task_entry_syms_in_expr(else_branch, mod_name, out);
            }
            _ => {}
        }
    }

    fn emit_baremetal_task_trampoline(
        out: &mut String,
        f: &FnDecl,
        fn_sym: &str,
        mod_name: &str,
        arch: BaremetalArch,
    ) {
        let tramp_sym = format!("__rts_task_entry_{}_{}", mod_name, f.name);
        let mut body = String::new();
        let mut call_args = Vec::new();
        let mut r_idx = 0usize;

        for p in &f.params {
            if let Some(cap) = &p.capability {
                match (&cap.kind, &cap.generic_arg) {
                    (CapabilityKind::ScopedArena(ArenaScope::Static), _) => {
                        call_args.push("ptr @__rts_static_arena_hdr".to_string());
                    }
                    (CapabilityKind::Framebuffer, _) => {
                        call_args.push("ptr @__rts_global_fb".to_string());
                    }
                    (CapabilityKind::MutColumn, Some(CapGenericArg::TypeName(t)))
                    | (CapabilityKind::ReadColumn, Some(CapGenericArg::TypeName(t))) => {
                        let r = format!("%tcol_{}", r_idx);
                        r_idx += 1;
                        body.push_str(&format!(
                            "  {} = load ptr, ptr @__rts_global_soa_col_{}, align 8\n",
                            r, t
                        ));
                        call_args.push(format!("ptr {}", r));
                    }
                    (CapabilityKind::MutSlice, _) | (CapabilityKind::ReadSlice, _) => {
                        call_args.push("%rts_slice_t zeroinitializer".to_string());
                    }
                    _ => {
                        call_args.push("ptr null".to_string());
                    }
                }
            } else {
                let p_ty = Self::map_param_llvm_type(p);
                if p_ty.starts_with('%') || p_ty.starts_with('{') || p_ty.starts_with('[') {
                    call_args.push(format!("{} zeroinitializer", p_ty));
                } else if p_ty == "ptr" {
                    call_args.push("ptr null".to_string());
                } else {
                    call_args.push(format!("{} 0", p_ty));
                }
            }
        }

        let ret_sig = f
            .return_type
            .as_ref()
            .map(Self::map_llvm_type)
            .unwrap_or_else(|| "void".to_string());
        if ret_sig == "void" {
            body.push_str(&format!("  call void @{}({})\n", fn_sym, call_args.join(", ")));
        } else {
            body.push_str(&format!(
                "  %_tres = call {} @{}({})\n",
                ret_sig,
                fn_sym,
                call_args.join(", ")
            ));
        }
        body.push_str("  br label %task_halt\ntask_halt:\n");
        if arch == BaremetalArch::Aarch64 {
            body.push_str("  call void asm sideeffect \"msr daifset, #15\\0Awfi\", \"~{memory}\"()\n");
        } else {
            body.push_str("  call void asm sideeffect \"cli\\0Ahlt\", \"~{dirflag},~{fpsr},~{flags}\"()\n");
        }
        body.push_str("  br label %task_halt\n");

        out.push_str(&format!(
            "define internal void @{}() #0 {{\nentry:\n{}}}\n\n",
            tramp_sym, body
        ));
    }

    fn collect_syscall_entry_syms_in_stmts(
        stmts: &[Stmt],
        mod_name: &str,
        out: &mut HashMap<String, String>,
    ) {
        for s in stmts {
            match s {
                Stmt::Let { value, .. } | Stmt::ExprStmt { expr: value, .. } => {
                    Self::collect_syscall_entry_syms_in_expr(value, mod_name, out);
                }
                Stmt::Assign { target, value, .. } => {
                    Self::collect_syscall_entry_syms_in_expr(target, mod_name, out);
                    Self::collect_syscall_entry_syms_in_expr(value, mod_name, out);
                }
                Stmt::If {
                    condition,
                    then_branch,
                    else_branch,
                    ..
                } => {
                    Self::collect_syscall_entry_syms_in_expr(condition, mod_name, out);
                    Self::collect_syscall_entry_syms_in_stmts(then_branch, mod_name, out);
                    if let Some(eb) = else_branch {
                        Self::collect_syscall_entry_syms_in_stmts(eb, mod_name, out);
                    }
                }
                Stmt::Match { expr, arms, .. } => {
                    Self::collect_syscall_entry_syms_in_expr(expr, mod_name, out);
                    for arm in arms {
                        Self::collect_syscall_entry_syms_in_stmts(&arm.body, mod_name, out);
                    }
                }
                Stmt::ForRange {
                    start, end, body, ..
                } => {
                    Self::collect_syscall_entry_syms_in_expr(start, mod_name, out);
                    Self::collect_syscall_entry_syms_in_expr(end, mod_name, out);
                    Self::collect_syscall_entry_syms_in_stmts(body, mod_name, out);
                }
                Stmt::While {
                    condition, body, ..
                } => {
                    Self::collect_syscall_entry_syms_in_expr(condition, mod_name, out);
                    Self::collect_syscall_entry_syms_in_stmts(body, mod_name, out);
                }
                Stmt::Return { value: Some(v), .. } => {
                    Self::collect_syscall_entry_syms_in_expr(v, mod_name, out);
                }
                Stmt::Return { value: None, .. } | Stmt::Break { .. } | Stmt::Continue { .. } => {
                }
            }
        }
    }

    fn collect_syscall_entry_syms_in_expr(
        expr: &Expr,
        mod_name: &str,
        out: &mut HashMap<String, String>,
    ) {
        match expr {
            Expr::MethodCall {
                receiver,
                method,
                args,
                ..
            } => {
                if method == "init_syscall" && args.len() == 1 {
                    if let Expr::Ident(fname, _) = &args[0] {
                        out.insert(
                            fname.clone(),
                            format!("@__rts_syscall_tramp_{}_{}", mod_name, fname),
                        );
                    }
                }
                Self::collect_syscall_entry_syms_in_expr(receiver, mod_name, out);
                for a in args {
                    Self::collect_syscall_entry_syms_in_expr(a, mod_name, out);
                }
            }
            Expr::StaticCall { args, .. } | Expr::ArrayLit { elements: args, .. } => {
                for a in args {
                    Self::collect_syscall_entry_syms_in_expr(a, mod_name, out);
                }
            }
            Expr::Binary { left, right, .. } => {
                Self::collect_syscall_entry_syms_in_expr(left, mod_name, out);
                Self::collect_syscall_entry_syms_in_expr(right, mod_name, out);
            }
            Expr::Unary { expr: inner, .. }
            | Expr::Cast { expr: inner, .. }
            | Expr::FieldAccess { receiver: inner, .. }
            | Expr::TryOp { expr: inner, .. } => {
                Self::collect_syscall_entry_syms_in_expr(inner, mod_name, out);
            }
            Expr::Index { receiver, index, .. } => {
                Self::collect_syscall_entry_syms_in_expr(receiver, mod_name, out);
                Self::collect_syscall_entry_syms_in_expr(index, mod_name, out);
            }
            Expr::StructInit { fields, .. } => {
                for (_, val) in fields {
                    Self::collect_syscall_entry_syms_in_expr(val, mod_name, out);
                }
            }
            Expr::IfExpr {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                Self::collect_syscall_entry_syms_in_expr(cond, mod_name, out);
                Self::collect_syscall_entry_syms_in_expr(then_branch, mod_name, out);
                Self::collect_syscall_entry_syms_in_expr(else_branch, mod_name, out);
            }
            _ => {}
        }
    }

    fn emit_baremetal_syscall_trampoline(
        out: &mut String,
        f: &FnDecl,
        fn_sym: &str,
        mod_name: &str,
    ) {
        let tramp_sym = format!("__rts_syscall_tramp_{}_{}", mod_name, f.name);
        let mut body = String::new();
        let mut call_args = Vec::new();
        let mut r_idx = 0usize;
        let reg_params = ["%nr", "%a0", "%a1", "%a2"];
        let mut reg_arg_idx = 0usize;

        for p in &f.params {
            if let Some(cap) = &p.capability {
                match (&cap.kind, &cap.generic_arg) {
                    (CapabilityKind::ScopedArena(ArenaScope::Static), _) => {
                        call_args.push("ptr @__rts_static_arena_hdr".to_string());
                    }
                    (CapabilityKind::Framebuffer, _) => {
                        call_args.push("ptr @__rts_global_fb".to_string());
                    }
                    (CapabilityKind::MutColumn, Some(CapGenericArg::TypeName(t)))
                    | (CapabilityKind::ReadColumn, Some(CapGenericArg::TypeName(t))) => {
                        let r = format!("%scol_{}", r_idx);
                        r_idx += 1;
                        body.push_str(&format!(
                            "  {} = load ptr, ptr @__rts_global_soa_col_{}, align 8\n",
                            r, t
                        ));
                        call_args.push(format!("ptr {}", r));
                    }
                    (CapabilityKind::MutSlice, _) | (CapabilityKind::ReadSlice, _) => {
                        call_args.push("%rts_slice_t zeroinitializer".to_string());
                    }
                    _ => {
                        call_args.push("ptr null".to_string());
                    }
                }
            } else {
                let p_ty = Self::map_param_llvm_type(p);
                if reg_arg_idx < reg_params.len()
                    && matches!(p_ty.as_str(), "i64" | "i32" | "i16" | "i8" | "i1")
                {
                    let src = reg_params[reg_arg_idx];
                    reg_arg_idx += 1;
                    if p_ty == "i64" {
                        call_args.push(format!("i64 {}", src));
                    } else {
                        let tr = format!("%sarg_{}", r_idx);
                        r_idx += 1;
                        body.push_str(&format!("  {} = trunc i64 {} to {}\n", tr, src, p_ty));
                        call_args.push(format!("{} {}", p_ty, tr));
                    }
                } else if p_ty.starts_with('%') || p_ty.starts_with('{') || p_ty.starts_with('[') {
                    call_args.push(format!("{} zeroinitializer", p_ty));
                } else if p_ty == "ptr" {
                    call_args.push("ptr null".to_string());
                } else {
                    call_args.push(format!("{} 0", p_ty));
                }
            }
        }

        let ret_sig = f
            .return_type
            .as_ref()
            .map(Self::map_llvm_type)
            .unwrap_or_else(|| "void".to_string());
        if ret_sig == "void" {
            body.push_str(&format!("  call void @{}({})\n", fn_sym, call_args.join(", ")));
            body.push_str("  ret i64 0\n");
        } else if ret_sig == "i64" {
            body.push_str(&format!(
                "  %sret = call i64 @{}({})\n  ret i64 %sret\n",
                fn_sym,
                call_args.join(", ")
            ));
        } else {
            body.push_str(&format!(
                "  %sret = call {} @{}({})\n  %sret64 = zext {} %sret to i64\n  ret i64 %sret64\n",
                ret_sig,
                fn_sym,
                call_args.join(", "),
                ret_sig
            ));
        }

        out.push_str(&format!(
            "define internal i64 @{}(i64 %nr, i64 %a0, i64 %a1, i64 %a2) #0 {{\nentry:\n{}}}\n\n",
            tramp_sym, body
        ));
    }

    fn emit_userspace_entry(out: &mut String, f: &FnDecl, fn_sym: &str) {
        let mut body = String::from("define dso_local void @_start() #0 section \".text.start\" {\nentry:\n");
        let mut call_args = Vec::new();
        for p in &f.params {
            if let Some(cap) = &p.capability {
                match cap.kind {
                    CapabilityKind::ScopedArena(ArenaScope::Static) => {
                        call_args.push("ptr @__rts_static_arena_hdr".to_string());
                    }
                    _ => {
                        call_args.push("ptr null".to_string());
                    }
                }
            } else {
                let p_ty = Self::map_param_llvm_type(p);
                if p_ty.starts_with('%') || p_ty.starts_with('{') || p_ty.starts_with('[') {
                    call_args.push(format!("{p_ty} zeroinitializer"));
                } else if p_ty == "ptr" {
                    call_args.push("ptr null".to_string());
                } else {
                    call_args.push(format!("{p_ty} 0"));
                }
            }
        }
        let ret_sig = f
            .return_type
            .as_ref()
            .map(Self::map_llvm_type)
            .unwrap_or_else(|| "void".to_string());
        let exit_val = if ret_sig == "void" {
            body.push_str(&format!("  call void @{fn_sym}({})\n", call_args.join(", ")));
            "0".to_string()
        } else if ret_sig == "i64" {
            body.push_str(&format!(
                "  %_ures = call i64 @{fn_sym}({})\n",
                call_args.join(", ")
            ));
            "%_ures".to_string()
        } else {
            body.push_str(&format!(
                "  %_ures = call {ret_sig} @{fn_sym}({})\n  %_u64 = zext {ret_sig} %_ures to i64\n",
                call_args.join(", ")
            ));
            "%_u64".to_string()
        };
        body.push_str(&format!(
            "  call void asm sideeffect \"syscall\", \"{{rax}},{{rdi}},~{{rcx}},~{{r11}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i64 60, i64 {exit_val})\n\
  br label %user_halt\n\
user_halt:\n\
  br label %user_halt\n\
}}\n\n"
        ));
        out.push_str(&body);
    }

    fn emit_baremetal_limine_entry(
        out: &mut String,
        f: &FnDecl,
        fn_sym: &str,
        struct_field_indices: &HashMap<(String, String), (usize, String)>,
        arch: BaremetalArch,
    ) {
        let m_start_0 = 0xf6b8f4b39de7d1ae_u64 as i64;
        let m_start_1 = 0xfab91a6940fcb9cf_u64 as i64;
        let m_start_2 = 0x785c6ed015d3e316_u64 as i64;
        let m_start_3 = 0x181e920a7852b9d9_u64 as i64;

        let base_0 = 0xf9562b2d5c95a6c8_u64 as i64;
        let base_1 = 0x6a7b384944536bdc_u64 as i64;

        let c_0 = 0xc7b1dd30df4c8b88_u64 as i64;
        let c_1 = 0x0a82e883a194f07b_u64 as i64;
        let fb_2 = 0x9d5827dcd881dd75_u64 as i64;
        let fb_3 = 0xa3148604f6fab11b_u64 as i64;
        let hh_2 = 0x48dcf1cb8ad2b852_u64 as i64;
        let hh_3 = 0x63984e959a98244b_u64 as i64;
        let mm_2 = 0x67cf3d9d378a806f_u64 as i64;
        let mm_3 = 0xe304acdfc50c3c62_u64 as i64;
        let mod_2 = 0x3e7e279702be32af_u64 as i64;
        let mod_3 = 0xca1c4f3bd1280cee_u64 as i64;
        let mp_2 = 0x95a67b819a1b857e_u64 as i64;
        let mp_3 = 0xa0b61b723b6a73e0_u64 as i64;

        let m_end_0 = 0xadc0e0531bb10d03_u64 as i64;
        let m_end_1 = 0x95726b4f747a1d96_u64 as i64;

        out.push_str(&format!(
            "%rts_limine_req_t = type {{ [4 x i64], i64, ptr }}\n\
%rts_limine_mp_req_t = type {{ [4 x i64], i64, ptr, i64 }}\n\
@limine_requests_start_marker = dso_local global [4 x i64] [i64 {m_start_0}, i64 {m_start_1}, i64 {m_start_2}, i64 {m_start_3}], section \".requests_start_marker\", align 8\n\
@limine_base_revision = dso_local global [3 x i64] [i64 {base_0}, i64 {base_1}, i64 3], section \".requests\", align 8\n\
@__rts_limine_fb_req = dso_local global %rts_limine_req_t {{ [4 x i64] [i64 {c_0}, i64 {c_1}, i64 {fb_2}, i64 {fb_3}], i64 0, ptr null }}, section \".requests\", align 8\n\
@__rts_limine_hhdm_req = dso_local global %rts_limine_req_t {{ [4 x i64] [i64 {c_0}, i64 {c_1}, i64 {hh_2}, i64 {hh_3}], i64 0, ptr null }}, section \".requests\", align 8\n\
@__rts_limine_memmap_req = dso_local global %rts_limine_req_t {{ [4 x i64] [i64 {c_0}, i64 {c_1}, i64 {mm_2}, i64 {mm_3}], i64 0, ptr null }}, section \".requests\", align 8\n\
@__rts_limine_module_req = dso_local global %rts_limine_req_t {{ [4 x i64] [i64 {c_0}, i64 {c_1}, i64 {mod_2}, i64 {mod_3}], i64 0, ptr null }}, section \".requests\", align 8\n\
@__rts_limine_mp_req = dso_local global %rts_limine_mp_req_t {{ [4 x i64] [i64 {c_0}, i64 {c_1}, i64 {mp_2}, i64 {mp_3}], i64 0, ptr null, i64 0 }}, section \".requests\", align 8\n\
@limine_requests_end_marker = dso_local global [2 x i64] [i64 {m_end_0}, i64 {m_end_1}], section \".requests_end_marker\", align 8\n\
@llvm.used = appending global [8 x ptr] [ptr @limine_requests_start_marker, ptr @limine_base_revision, ptr @__rts_limine_fb_req, ptr @__rts_limine_hhdm_req, ptr @__rts_limine_memmap_req, ptr @__rts_limine_module_req, ptr @__rts_limine_mp_req, ptr @limine_requests_end_marker], section \"llvm.metadata\"\n\
@__rts_smp_mailbox = dso_local global [4 x i64] zeroinitializer, align 64\n\
@__rts_smp_ring3_cfg = dso_local global [8 x i64] zeroinitializer, align 64\n\
define dso_local void @__rts_ap_trampoline(ptr %mp_info) #0 {{\n\
entry:\n\
  call void @__rts_ap_init_cpu()\n\
  %lapic_p = getelementptr inbounds i8, ptr %mp_info, i64 4\n\
  %lapic32 = load i32, ptr %lapic_p, align 4\n\
  %lapic64 = zext i32 %lapic32 to i64\n\
  %slot3 = getelementptr inbounds [4 x i64], ptr @__rts_smp_mailbox, i64 0, i64 3\n\
  store volatile i64 %lapic64, ptr %slot3, align 8\n\
  %slot1 = getelementptr inbounds [4 x i64], ptr @__rts_smp_mailbox, i64 0, i64 1\n\
  br label %loop\n\
loop:\n\
  %i = phi i64 [ 0, %entry ], [ %ni, %unlocked ]\n\
  %done = icmp uge i64 %i, 1000\n\
  br i1 %done, label %finish, label %spin\n\
spin:\n\
  %cmpx = cmpxchg ptr @__rts_smp_mailbox, i64 0, i64 1 seq_cst monotonic\n\
  %acq = extractvalue {{ i64, i1 }} %cmpx, 1\n\
  br i1 %acq, label %crit, label %spin\n\
crit:\n\
  %cur = load volatile i64, ptr %slot1, align 8\n\
  %nxt = add i64 %cur, 1\n\
  store volatile i64 %nxt, ptr %slot1, align 8\n\
  store atomic i64 0, ptr @__rts_smp_mailbox release, align 8\n\
  br label %unlocked\n\
unlocked:\n\
  %ni = add i64 %i, 1\n\
  br label %loop\n\
finish:\n\
  %svr_p = inttoptr i64 -1878982416 to ptr\n\
  store volatile i32 511, ptr %svr_p, align 4\n\
  %tpr_p = inttoptr i64 -1878982528 to ptr\n\
  store volatile i32 0, ptr %tpr_p, align 4\n\
  %slot2 = getelementptr inbounds [4 x i64], ptr @__rts_smp_mailbox, i64 0, i64 2\n\
  store atomic i64 1, ptr %slot2 release, align 8\n\
  br label %ap_wait\n\
ap_wait:\n\
  call void asm sideeffect \"cli\", \"~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"()\n\
  %cmd_p = getelementptr inbounds [8 x i64], ptr @__rts_smp_ring3_cfg, i64 0, i64 0\n\
  %cmd = load atomic i64, ptr %cmd_p acquire, align 8\n\
  %run_r3 = icmp eq i64 %cmd, 1\n\
  br i1 %run_r3, label %ap_run_r3, label %ap_sleep\n\
ap_sleep:\n\
  call void asm sideeffect \"sti\\0Ahlt\", \"~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"()\n\
  br label %ap_wait\n\
ap_run_r3:\n\
  call void asm sideeffect \"cli\", \"~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"()\n\
  %p_pml4 = getelementptr inbounds [8 x i64], ptr @__rts_smp_ring3_cfg, i64 0, i64 1\n\
  %p_rip = getelementptr inbounds [8 x i64], ptr @__rts_smp_ring3_cfg, i64 0, i64 2\n\
  %p_rsp = getelementptr inbounds [8 x i64], ptr @__rts_smp_ring3_cfg, i64 0, i64 3\n\
  %p_ex = getelementptr inbounds [8 x i64], ptr @__rts_smp_ring3_cfg, i64 0, i64 4\n\
  %p_done = getelementptr inbounds [8 x i64], ptr @__rts_smp_ring3_cfg, i64 0, i64 5\n\
  %p_kpml4 = getelementptr inbounds [8 x i64], ptr @__rts_smp_ring3_cfg, i64 0, i64 6\n\
  %ap_pml4 = load volatile i64, ptr %p_pml4, align 8\n\
  %ap_rip = load volatile i64, ptr %p_rip, align 8\n\
  %ap_rsp = load volatile i64, ptr %p_rsp, align 8\n\
  %kpml4 = load volatile i64, ptr %p_kpml4, align 8\n\
  call void asm sideeffect \"movq $0, %cr3\", \"r,~{{memory}}\"(i64 %ap_pml4)\n\
  %ex = call i64 @__rts_enter_ring3(i64 %ap_rip, i64 %ap_rsp)\n\
  call void asm sideeffect \"movq $0, %cr3\", \"r,~{{memory}}\"(i64 %kpml4)\n\
  store volatile i64 %ex, ptr %p_ex, align 8\n\
  store atomic i64 0, ptr %cmd_p release, align 8\n\
  store atomic i64 1, ptr %p_done release, align 8\n\
  br label %ap_wait\n\
}}\n\n"
        ));

        let mut boot_param_info: Option<(usize, String)> = None;
        for (idx, p) in f.params.iter().enumerate() {
            if p.capability.is_none() && !p.is_inout {
                if let TypeExpr::Named { name, .. } = &p.ty {
                    boot_param_info = Some((idx, name.clone()));
                    break;
                }
            }
        }
        let needs_fb = f.params.iter().any(|p| {
            matches!(
                &p.capability,
                Some(cap) if cap.kind == CapabilityKind::Framebuffer
            )
        });
        let needs_memmap = f.params.iter().any(|p| {
            matches!(
                &p.capability,
                Some(cap) if matches!(cap.kind, CapabilityKind::ReadSlice | CapabilityKind::MutSlice)
            )
        });
        let has_mem_map_entries_field = boot_param_info
            .as_ref()
            .is_some_and(|(_, s_name)| {
                struct_field_indices.contains_key(&(s_name.clone(), "mem_map_entries".to_string()))
            });

        let mut body = String::from("define dso_local void @_start() #0 section \".text.boot\" {\nentry:\n");
        let mut r_id = 0usize;
        let mut next_r = |prefix: &str| {
            let s = format!("%{}_{}", prefix, r_id);
            r_id += 1;
            s
        };

        let store_boot_field = |out_buf: &mut String,
                                next_reg_fn: &mut dyn FnMut(&str) -> String,
                                s_name: &str,
                                field: &str,
                                src_val: &str,
                                src_ty: &str| {
            if let Some((f_idx, f_ll_ty)) = struct_field_indices.get(&(s_name.to_string(), field.to_string())) {
                let gep = next_reg_fn("bf_p");
                out_buf.push_str(&format!(
                    "  {gep} = getelementptr inbounds %{s_name}_t, ptr %boot_slot, i32 0, i32 {f_idx}\n"
                ));
                let align = match f_ll_ty.as_str() {
                    "i64" | "ptr" => 8,
                    "i32" => 4,
                    "i16" => 2,
                    _ => 1,
                };
                if f_ll_ty == src_ty {
                    out_buf.push_str(&format!(
                        "  store {f_ll_ty} {src_val}, ptr {gep}, align {align}\n"
                    ));
                } else if src_ty == "i64" && matches!(f_ll_ty.as_str(), "i32" | "i16" | "i8") {
                    let tr = next_reg_fn("bf_tr");
                    out_buf.push_str(&format!("  {tr} = trunc i64 {src_val} to {f_ll_ty}\n"));
                    out_buf.push_str(&format!("  store {f_ll_ty} {tr}, ptr {gep}, align {align}\n"));
                } else if src_ty == "i16" && matches!(f_ll_ty.as_str(), "i64" | "i32") {
                    let zx = next_reg_fn("bf_zx");
                    out_buf.push_str(&format!("  {zx} = zext i16 {src_val} to {f_ll_ty}\n"));
                    out_buf.push_str(&format!("  store {f_ll_ty} {zx}, ptr {gep}, align {align}\n"));
                } else if src_ty == "i16" && f_ll_ty == "i8" {
                    let tr = next_reg_fn("bf_tr");
                    out_buf.push_str(&format!("  {tr} = trunc i16 {src_val} to i8\n"));
                    out_buf.push_str(&format!("  store i8 {tr}, ptr {gep}, align 1\n"));
                }
            }
        };

        if needs_fb {
            body.push_str("  store %rts_framebuffer_t zeroinitializer, ptr @__rts_global_fb, align 8\n");
        }
        if needs_memmap {
            body.push_str("  %mm_count_slot = alloca i64, align 8\n");
            body.push_str("  store i64 0, ptr %mm_count_slot, align 8\n");
        }
        if let Some((_, ref s_name)) = boot_param_info {
            body.push_str(&format!("  %boot_slot = alloca %{s_name}_t, align 8\n"));
            body.push_str(&format!("  store %{s_name}_t zeroinitializer, ptr %boot_slot, align 8\n"));
            let magic_lit = "5497010817488056371"; // 0x4C494D494E453033 ("LIMINE03")
            store_boot_field(&mut body, &mut next_r, s_name, "magic", magic_lit, "i64");
        }

        if let Some((_, ref s_name)) = boot_param_info {
            if struct_field_indices.contains_key(&(s_name.clone(), "hhdm_offset".to_string())) {
                body.push_str("  %hhdm_rp = getelementptr inbounds %rts_limine_req_t, ptr @__rts_limine_hhdm_req, i32 0, i32 2\n");
                body.push_str("  %hhdm_r = load ptr, ptr %hhdm_rp, align 8\n");
                body.push_str("  %has_hhdm = icmp ne ptr %hhdm_r, null\n");
                body.push_str("  br i1 %has_hhdm, label %hhdm_ok, label %hhdm_done\n");
                body.push_str("hhdm_ok:\n");
                body.push_str("  %hhdm_op = getelementptr inbounds { i64, i64 }, ptr %hhdm_r, i32 0, i32 1\n");
                body.push_str("  %hhdm_off = load i64, ptr %hhdm_op, align 8\n");
                store_boot_field(&mut body, &mut next_r, s_name, "hhdm_offset", "%hhdm_off", "i64");
                body.push_str("  br label %hhdm_done\n");
                body.push_str("hhdm_done:\n");
            }
        }

        if needs_memmap || has_mem_map_entries_field {
            body.push_str("  %mm_rp = getelementptr inbounds %rts_limine_req_t, ptr @__rts_limine_memmap_req, i32 0, i32 2\n");
            body.push_str("  %mm_r = load ptr, ptr %mm_rp, align 8\n");
            body.push_str("  %has_mm = icmp ne ptr %mm_r, null\n");
            body.push_str("  br i1 %has_mm, label %mm_ok, label %mm_done\n");
            body.push_str("mm_ok:\n");
            body.push_str("  %mm_cp = getelementptr inbounds { i64, i64, ptr }, ptr %mm_r, i32 0, i32 1\n");
            body.push_str("  %mm_cnt = load i64, ptr %mm_cp, align 8\n");
            if let Some((_, ref s_name)) = boot_param_info {
                if has_mem_map_entries_field {
                    store_boot_field(&mut body, &mut next_r, s_name, "mem_map_entries", "%mm_cnt", "i64");
                }
            }
            if needs_memmap {
                body.push_str("  %mm_over = icmp ugt i64 %mm_cnt, 128\n");
                body.push_str("  %mm_clamped = select i1 %mm_over, i64 128, i64 %mm_cnt\n");
                body.push_str("  %mm_ap = getelementptr inbounds { i64, i64, ptr }, ptr %mm_r, i32 0, i32 2\n");
                body.push_str("  %mm_arr = load ptr, ptr %mm_ap, align 8\n");
                body.push_str("  %has_mm_arr = icmp ne ptr %mm_arr, null\n");
                body.push_str("  br i1 %has_mm_arr, label %mm_copy_prep, label %mm_done\n");
                body.push_str("mm_copy_prep:\n");
                body.push_str("  store i64 %mm_clamped, ptr %mm_count_slot, align 8\n");
                body.push_str("  br label %mm_copy_cond\n");
                body.push_str("mm_copy_cond:\n");
                body.push_str("  %mm_i = phi i64 [ 0, %mm_copy_prep ], [ %mm_i1, %mm_copy_next ]\n");
                body.push_str("  %mm_more = icmp ult i64 %mm_i, %mm_clamped\n");
                body.push_str("  br i1 %mm_more, label %mm_copy_body, label %mm_done\n");
                body.push_str("mm_copy_body:\n");
                body.push_str("  %ep_p = getelementptr inbounds ptr, ptr %mm_arr, i64 %mm_i\n");
                body.push_str("  %ep = load ptr, ptr %ep_p, align 8\n");
                body.push_str("  %ep_ok = icmp ne ptr %ep, null\n");
                body.push_str("  br i1 %ep_ok, label %mm_copy_fields, label %mm_copy_next\n");
                body.push_str("mm_copy_fields:\n");
                body.push_str("  %src0_p = getelementptr inbounds { i64, i64, i64 }, ptr %ep, i32 0, i32 0\n");
                body.push_str("  %src0 = load i64, ptr %src0_p, align 8\n");
                body.push_str("  %src1_p = getelementptr inbounds { i64, i64, i64 }, ptr %ep, i32 0, i32 1\n");
                body.push_str("  %src1 = load i64, ptr %src1_p, align 8\n");
                body.push_str("  %src2_p = getelementptr inbounds { i64, i64, i64 }, ptr %ep, i32 0, i32 2\n");
                body.push_str("  %src2 = load i64, ptr %src2_p, align 8\n");
                body.push_str("  %dst = getelementptr inbounds [128 x { i64, i64, i64 }], ptr @__rts_boot_memmap, i64 0, i64 %mm_i\n");
                body.push_str("  %dst0_p = getelementptr inbounds { i64, i64, i64 }, ptr %dst, i32 0, i32 0\n");
                body.push_str("  store i64 %src0, ptr %dst0_p, align 8\n");
                body.push_str("  %dst1_p = getelementptr inbounds { i64, i64, i64 }, ptr %dst, i32 0, i32 1\n");
                body.push_str("  store i64 %src1, ptr %dst1_p, align 8\n");
                body.push_str("  %dst2_p = getelementptr inbounds { i64, i64, i64 }, ptr %dst, i32 0, i32 2\n");
                body.push_str("  store i64 %src2, ptr %dst2_p, align 8\n");
                body.push_str("  br label %mm_copy_next\n");
                body.push_str("mm_copy_next:\n");
                body.push_str("  %mm_i1 = add i64 %mm_i, 1\n");
                body.push_str("  br label %mm_copy_cond, !llvm.loop !0\n");
            } else {
                body.push_str("  br label %mm_done\n");
            }
            body.push_str("mm_done:\n");
        }

        if needs_fb || boot_param_info.is_some() {
            body.push_str("  %fb_rp = getelementptr inbounds %rts_limine_req_t, ptr @__rts_limine_fb_req, i32 0, i32 2\n");
            body.push_str("  %fb_r = load ptr, ptr %fb_rp, align 8\n");
            body.push_str("  %has_fb_r = icmp ne ptr %fb_r, null\n");
            body.push_str("  br i1 %has_fb_r, label %fb_chk_cnt, label %fb_done\n");
            body.push_str("fb_chk_cnt:\n");
            body.push_str("  %fb_cp = getelementptr inbounds { i64, i64, ptr }, ptr %fb_r, i32 0, i32 1\n");
            body.push_str("  %fb_cnt = load i64, ptr %fb_cp, align 8\n");
            body.push_str("  %has_fb_1 = icmp ugt i64 %fb_cnt, 0\n");
            body.push_str("  br i1 %has_fb_1, label %fb_chk_arr, label %fb_done\n");
            body.push_str("fb_chk_arr:\n");
            body.push_str("  %fb_ap = getelementptr inbounds { i64, i64, ptr }, ptr %fb_r, i32 0, i32 2\n");
            body.push_str("  %fb_arr = load ptr, ptr %fb_ap, align 8\n");
            body.push_str("  %has_fb_arr = icmp ne ptr %fb_arr, null\n");
            body.push_str("  br i1 %has_fb_arr, label %fb_load_lfb, label %fb_done\n");
            body.push_str("fb_load_lfb:\n");
            body.push_str("  %lfb = load ptr, ptr %fb_arr, align 8\n");
            body.push_str("  %has_lfb = icmp ne ptr %lfb, null\n");
            body.push_str("  br i1 %has_lfb, label %fb_fill, label %fb_done\n");
            body.push_str("fb_fill:\n");
            body.push_str("  %lfb_addr_p = getelementptr inbounds { ptr, i64, i64, i64, i16 }, ptr %lfb, i32 0, i32 0\n");
            body.push_str("  %lfb_addr = load ptr, ptr %lfb_addr_p, align 8\n");
            body.push_str("  %lfb_w_p = getelementptr inbounds { ptr, i64, i64, i64, i16 }, ptr %lfb, i32 0, i32 1\n");
            body.push_str("  %lfb_w64 = load i64, ptr %lfb_w_p, align 8\n");
            body.push_str("  %lfb_h_p = getelementptr inbounds { ptr, i64, i64, i64, i16 }, ptr %lfb, i32 0, i32 2\n");
            body.push_str("  %lfb_h64 = load i64, ptr %lfb_h_p, align 8\n");
            body.push_str("  %lfb_pit_p = getelementptr inbounds { ptr, i64, i64, i64, i16 }, ptr %lfb, i32 0, i32 3\n");
            body.push_str("  %lfb_pit64 = load i64, ptr %lfb_pit_p, align 8\n");
            body.push_str("  %lfb_bpp_p = getelementptr inbounds { ptr, i64, i64, i64, i16 }, ptr %lfb, i32 0, i32 4\n");
            body.push_str("  %lfb_bpp16 = load i16, ptr %lfb_bpp_p, align 8\n");
            if needs_fb {
                body.push_str("  %lfb_w32 = trunc i64 %lfb_w64 to i32\n");
                body.push_str("  %lfb_h32 = trunc i64 %lfb_h64 to i32\n");
                body.push_str("  %lfb_pit32 = trunc i64 %lfb_pit64 to i32\n");
                body.push_str("  %cap_bp = getelementptr inbounds %rts_framebuffer_t, ptr @__rts_global_fb, i32 0, i32 0\n");
                body.push_str("  store ptr %lfb_addr, ptr %cap_bp, align 8\n");
                body.push_str("  %cap_wp = getelementptr inbounds %rts_framebuffer_t, ptr @__rts_global_fb, i32 0, i32 1\n");
                body.push_str("  store i32 %lfb_w32, ptr %cap_wp, align 4\n");
                body.push_str("  %cap_hp = getelementptr inbounds %rts_framebuffer_t, ptr @__rts_global_fb, i32 0, i32 2\n");
                body.push_str("  store i32 %lfb_h32, ptr %cap_hp, align 4\n");
                body.push_str("  %cap_pp = getelementptr inbounds %rts_framebuffer_t, ptr @__rts_global_fb, i32 0, i32 3\n");
                body.push_str("  store i32 %lfb_pit32, ptr %cap_pp, align 4\n");
            }
            if let Some((_, ref s_name)) = boot_param_info {
                body.push_str("  %lfb_addr64 = ptrtoint ptr %lfb_addr to i64\n");
                store_boot_field(&mut body, &mut next_r, s_name, "fb_addr", "%lfb_addr64", "i64");
                store_boot_field(&mut body, &mut next_r, s_name, "fb_width", "%lfb_w64", "i64");
                store_boot_field(&mut body, &mut next_r, s_name, "fb_height", "%lfb_h64", "i64");
                store_boot_field(&mut body, &mut next_r, s_name, "fb_pitch", "%lfb_pit64", "i64");
                store_boot_field(&mut body, &mut next_r, s_name, "fb_bpp", "%lfb_bpp16", "i16");
            }
            body.push_str("  br label %fb_done\n");
            body.push_str("fb_done:\n");
        }

        if let Some((_, ref s_name)) = boot_param_info {
            let has_initrd_addr =
                struct_field_indices.contains_key(&(s_name.clone(), "initrd_addr".to_string()));
            let has_initrd_size =
                struct_field_indices.contains_key(&(s_name.clone(), "initrd_size".to_string()));
            if has_initrd_addr || has_initrd_size {
                body.push_str("  %mod_rp = getelementptr inbounds %rts_limine_req_t, ptr @__rts_limine_module_req, i32 0, i32 2\n");
                body.push_str("  %mod_r = load ptr, ptr %mod_rp, align 8\n");
                body.push_str("  %has_mod_r = icmp ne ptr %mod_r, null\n");
                body.push_str("  br i1 %has_mod_r, label %mod_chk_cnt, label %mod_done\n");
                body.push_str("mod_chk_cnt:\n");
                body.push_str("  %mod_cp = getelementptr inbounds { i64, i64, ptr }, ptr %mod_r, i32 0, i32 1\n");
                body.push_str("  %mod_cnt = load i64, ptr %mod_cp, align 8\n");
                body.push_str("  %has_mod_1 = icmp ugt i64 %mod_cnt, 0\n");
                body.push_str("  br i1 %has_mod_1, label %mod_chk_arr, label %mod_done\n");
                body.push_str("mod_chk_arr:\n");
                body.push_str("  %mod_ap = getelementptr inbounds { i64, i64, ptr }, ptr %mod_r, i32 0, i32 2\n");
                body.push_str("  %mod_arr = load ptr, ptr %mod_ap, align 8\n");
                body.push_str("  %has_mod_arr = icmp ne ptr %mod_arr, null\n");
                body.push_str("  br i1 %has_mod_arr, label %mod_load_f, label %mod_done\n");
                body.push_str("mod_load_f:\n");
                body.push_str("  %lmod = load ptr, ptr %mod_arr, align 8\n");
                body.push_str("  %has_lmod = icmp ne ptr %lmod, null\n");
                body.push_str("  br i1 %has_lmod, label %mod_fill, label %mod_done\n");
                body.push_str("mod_fill:\n");
                body.push_str("  %lmod_addr_p = getelementptr inbounds { i64, ptr, i64 }, ptr %lmod, i32 0, i32 1\n");
                body.push_str("  %lmod_addr_ptr = load ptr, ptr %lmod_addr_p, align 8\n");
                body.push_str("  %lmod_addr64 = ptrtoint ptr %lmod_addr_ptr to i64\n");
                body.push_str("  %lmod_sz_p = getelementptr inbounds { i64, ptr, i64 }, ptr %lmod, i32 0, i32 2\n");
                body.push_str("  %lmod_sz64 = load i64, ptr %lmod_sz_p, align 8\n");
                if has_initrd_addr {
                    store_boot_field(&mut body, &mut next_r, s_name, "initrd_addr", "%lmod_addr64", "i64");
                }
                if has_initrd_size {
                    store_boot_field(&mut body, &mut next_r, s_name, "initrd_size", "%lmod_sz64", "i64");
                }
                body.push_str("  br label %mod_done\n");
                body.push_str("mod_done:\n");
            }
            let has_smp_resp =
                struct_field_indices.contains_key(&(s_name.clone(), "smp_resp_addr".to_string()));
            let has_smp_cnt =
                struct_field_indices.contains_key(&(s_name.clone(), "smp_cpu_count".to_string()));
            if has_smp_resp || has_smp_cnt {
                body.push_str("  %mp_rp = getelementptr inbounds %rts_limine_mp_req_t, ptr @__rts_limine_mp_req, i32 0, i32 2\n");
                body.push_str("  %mp_r = load ptr, ptr %mp_rp, align 8\n");
                body.push_str("  %has_mp_r = icmp ne ptr %mp_r, null\n");
                body.push_str("  br i1 %has_mp_r, label %mp_fill, label %mp_done\n");
                body.push_str("mp_fill:\n");
                body.push_str("  %mp_r64 = ptrtoint ptr %mp_r to i64\n");
                body.push_str("  %mp_cp = getelementptr inbounds i8, ptr %mp_r, i64 16\n");
                body.push_str("  %mp_cnt = load i64, ptr %mp_cp, align 8\n");
                if has_smp_resp {
                    store_boot_field(&mut body, &mut next_r, s_name, "smp_resp_addr", "%mp_r64", "i64");
                }
                if has_smp_cnt {
                    store_boot_field(&mut body, &mut next_r, s_name, "smp_cpu_count", "%mp_cnt", "i64");
                }
                body.push_str("  br label %mp_done\n");
                body.push_str("mp_done:\n");
            }
        }

        let mut call_args = Vec::new();
        for (idx, p) in f.params.iter().enumerate() {
            if let Some((b_idx, ref s_name)) = boot_param_info {
                if idx == b_idx {
                    let bv = next_r("boot_val");
                    body.push_str(&format!("  {bv} = load %{s_name}_t, ptr %boot_slot, align 8\n"));
                    call_args.push(format!("%{s_name}_t {bv}"));
                    continue;
                }
            }
            if let Some(cap) = &p.capability {
                match (&cap.kind, &cap.generic_arg) {
                    (CapabilityKind::ScopedArena(ArenaScope::Static), _) => {
                        call_args.push("ptr @__rts_static_arena_hdr".to_string());
                    }
                    (CapabilityKind::Framebuffer, _) => {
                        call_args.push("ptr @__rts_global_fb".to_string());
                    }
                    (CapabilityKind::MutColumn, Some(CapGenericArg::TypeName(t)))
                    | (CapabilityKind::ReadColumn, Some(CapGenericArg::TypeName(t))) => {
                        let col = next_r("col");
                        body.push_str(&format!(
                            "  {col} = load ptr, ptr @__rts_global_soa_col_{t}, align 8\n"
                        ));
                        call_args.push(format!("ptr {col}"));
                    }
                    (CapabilityKind::MutSlice, _) | (CapabilityKind::ReadSlice, _) => {
                        let mm_n = next_r("mm_n");
                        let sl0 = next_r("mm_sl0");
                        let sl1 = next_r("mm_sl1");
                        body.push_str(&format!(
                            "  {mm_n} = load i64, ptr %mm_count_slot, align 8\n\
  {sl0} = insertvalue %rts_slice_t zeroinitializer, ptr @__rts_boot_memmap, 0\n\
  {sl1} = insertvalue %rts_slice_t {sl0}, i64 {mm_n}, 1\n"
                        ));
                        call_args.push(format!("%rts_slice_t {sl1}"));
                    }
                    _ => {
                        call_args.push("ptr null".to_string());
                    }
                }
            } else {
                let p_ty = Self::map_param_llvm_type(p);
                if p_ty.starts_with('%') || p_ty.starts_with('{') || p_ty.starts_with('[') {
                    call_args.push(format!("{p_ty} zeroinitializer"));
                } else if p_ty == "ptr" {
                    call_args.push("ptr null".to_string());
                } else {
                    call_args.push(format!("{p_ty} 0"));
                }
            }
        }

        let ret_sig = f
            .return_type
            .as_ref()
            .map(Self::map_llvm_type)
            .unwrap_or_else(|| "void".to_string());
        if ret_sig == "void" {
            body.push_str(&format!(
                "  call void @{fn_sym}({})\n",
                call_args.join(", ")
            ));
        } else {
            body.push_str(&format!(
                "  %_kres = call {ret_sig} @{fn_sym}({})\n",
                call_args.join(", ")
            ));
        }
        body.push_str("  br label %halt_loop\n");
        body.push_str("halt_loop:\n");
        match arch {
            BaremetalArch::X86_64 => {
                body.push_str("  call void asm sideeffect \"cli\\0Ahlt\", \"~{dirflag},~{fpsr},~{flags}\"()\n");
            }
            BaremetalArch::Aarch64 => {
                body.push_str("  call void asm sideeffect \"msr daifset, #2\\0Awfi\", \"~{memory}\"()\n");
            }
            BaremetalArch::UserspaceX86_64 => {}
        }
        body.push_str("  br label %halt_loop\n}\n\n");
        out.push_str(&body);
    }

    fn emit_baremetal_helpers(out: &mut String, static_arena_bytes: usize, arch: BaremetalArch) {
        let arena_bytes = if arch == BaremetalArch::UserspaceX86_64 {
            4096
        } else {
            static_arena_bytes
        };
        out.push_str(&format!(
            r#"; ==========================================================================
; RustTS Bare-Metal Freestanding Runtime (ZERO libc / ZERO OS dependencies)
; ==========================================================================
@__rts_static_arena_buf = internal global [{bytes} x i8] zeroinitializer, align 64
@__rts_static_arena_off = internal global i64 0, align 8
@__rts_static_arena_hdr = internal global %rts_arena_t {{ ptr @__rts_static_arena_buf, i64 {bytes}, i64 0, i64 0 }}, align 8
@__rts_global_fb = internal global %rts_framebuffer_t zeroinitializer, align 8
@__rts_boot_memmap = internal global [128 x {{ i64, i64, i64 }}] zeroinitializer, align 8
@__rts_idt_handlers = internal global [256 x ptr] zeroinitializer, align 16
@__rts_idt_loaded_flag = internal global i8 0, align 1

define internal ptr @__rts_static_arena_alloc(i64 %count, i64 %elem_sz) #0 {{
entry:
  %bytes = mul i64 %count, %elem_sz
  %cur = load i64, ptr @__rts_static_arena_off, align 8
  %add63 = add i64 %cur, 63
  %aligned = and i64 %add63, -64
  %next = add i64 %aligned, %bytes
  %fits = icmp ule i64 %next, {bytes}
  br i1 %fits, label %ok, label %oom
ok:
  store i64 %next, ptr @__rts_static_arena_off, align 8
  %hdr_used = getelementptr inbounds %rts_arena_t, ptr @__rts_static_arena_hdr, i32 0, i32 2
  store i64 %next, ptr %hdr_used, align 8
  %ptr = getelementptr inbounds [{bytes} x i8], ptr @__rts_static_arena_buf, i64 0, i64 %aligned
  call void @llvm.memset.p0.i64(ptr %ptr, i8 0, i64 %bytes, i1 false)
  ret ptr %ptr
oom:
  ret ptr null
}}

define internal i64 @__rts_arena_used_bytes(ptr %a) #0 {{
entry:
  %is_null = icmp eq ptr %a, null
  br i1 %is_null, label %ret0, label %rd
rd:
  %p = getelementptr inbounds %rts_arena_t, ptr %a, i32 0, i32 2
  %v = load i64, ptr %p, align 8
  ret i64 %v
ret0:
  ret i64 0
}}

define internal i64 @__rts_arena_capacity_bytes(ptr %a) #0 {{
entry:
  %is_null = icmp eq ptr %a, null
  br i1 %is_null, label %ret0, label %rd
rd:
  %p = getelementptr inbounds %rts_arena_t, ptr %a, i32 0, i32 1
  %v = load i64, ptr %p, align 8
  ret i64 %v
ret0:
  ret i64 0
}}

define internal i64 @__rts_str_len(ptr %s) #0 {{
entry:
  %is_null = icmp eq ptr %s, null
  br i1 %is_null, label %ret0, label %loop
loop:
  %i = phi i64 [ 0, %entry ], [ %next_i, %step ]
  %p = getelementptr inbounds i8, ptr %s, i64 %i
  %ch = load i8, ptr %p, align 1
  %is_end = icmp eq i8 %ch, 0
  br i1 %is_end, label %done, label %step
step:
  %next_i = add i64 %i, 1
  br label %loop
done:
  ret i64 %i
ret0:
  ret i64 0
}}

define internal i8 @__rts_str_byte_at(ptr %s, i64 %idx) #0 {{
entry:
  %is_null = icmp eq ptr %s, null
  %neg = icmp slt i64 %idx, 0
  %bad = or i1 %is_null, %neg
  br i1 %bad, label %ret0, label %chk
chk:
  %ln = call i64 @__rts_str_len(ptr %s)
  %in_rng = icmp ult i64 %idx, %ln
  br i1 %in_rng, label %rd, label %ret0
rd:
  %ep = getelementptr inbounds i8, ptr %s, i64 %idx
  %v = load i8, ptr %ep, align 1
  ret i8 %v
ret0:
  ret i8 0
}}

define internal void @__rts_fixed_str_clear(ptr %fs) #0 {{
entry:
  store i32 0, ptr %fs, align 4
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  store i8 0, ptr %buf, align 1
  ret void
}}

define internal void @__rts_fixed_str_push_cstr(ptr %fs, i32 %cap, ptr %src) #0 {{
entry:
  %is_null = icmp eq ptr %src, null
  br i1 %is_null, label %done, label %init
init:
  %cur0 = load i32, ptr %fs, align 4
  %cap_m1 = sub i32 %cap, 1
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  br label %loop
loop:
  %i = phi i64 [ 0, %init ], [ %i1, %copy ]
  %cur = phi i32 [ %cur0, %init ], [ %cur1, %copy ]
  %has_space = icmp ult i32 %cur, %cap_m1
  br i1 %has_space, label %rd, label %finish
rd:
  %sp = getelementptr inbounds i8, ptr %src, i64 %i
  %ch = load i8, ptr %sp, align 1
  %is_end = icmp eq i8 %ch, 0
  br i1 %is_end, label %finish, label %copy
copy:
  %cur64 = zext i32 %cur to i64
  %dp = getelementptr inbounds i8, ptr %buf, i64 %cur64
  store i8 %ch, ptr %dp, align 1
  %i1 = add i64 %i, 1
  %cur1 = add i32 %cur, 1
  br label %loop
finish:
  %cur_fin = phi i32 [ %cur, %loop ], [ %cur, %rd ]
  %fin64 = zext i32 %cur_fin to i64
  %nul_p = getelementptr inbounds i8, ptr %buf, i64 %fin64
  store i8 0, ptr %nul_p, align 1
  store i32 %cur_fin, ptr %fs, align 4
  br label %done
done:
  ret void
}}

define internal void @__rts_fixed_str_push_u64(ptr %fs, i32 %cap, i64 %v) #0 {{
entry:
  %tmp = alloca [24 x i8], align 1
  %cur0 = load i32, ptr %fs, align 4
  %cap_m1 = sub i32 %cap, 1
  %is_zero = icmp eq i64 %v, 0
  br i1 %is_zero, label %emit_zero, label %conv_loop
emit_zero:
  %ok0 = icmp ult i32 %cur0, %cap_m1
  br i1 %ok0, label %wr0, label %done
wr0:
  %buf0 = getelementptr inbounds i8, ptr %fs, i64 4
  %c64 = zext i32 %cur0 to i64
  %p0 = getelementptr inbounds i8, ptr %buf0, i64 %c64
  store i8 48, ptr %p0, align 1
  %c1 = add i32 %cur0, 1
  %c1_64 = zext i32 %c1 to i64
  %pn = getelementptr inbounds i8, ptr %buf0, i64 %c1_64
  store i8 0, ptr %pn, align 1
  store i32 %c1, ptr %fs, align 4
  br label %done
conv_loop:
  %rem_val = phi i64 [ %v, %entry ], [ %div, %conv_loop ]
  %cnt = phi i32 [ 0, %entry ], [ %cnt1, %conv_loop ]
  %rem10 = urem i64 %rem_val, 10
  %dig8 = trunc i64 %rem10 to i8
  %ascii = add i8 %dig8, 48
  %cnt64 = zext i32 %cnt to i64
  %tp = getelementptr inbounds [24 x i8], ptr %tmp, i64 0, i64 %cnt64
  store i8 %ascii, ptr %tp, align 1
  %div = udiv i64 %rem_val, 10
  %cnt1 = add i32 %cnt, 1
  %more = icmp ugt i64 %div, 0
  br i1 %more, label %conv_loop, label %emit_loop
emit_loop:
  %k = phi i32 [ %cnt1, %conv_loop ], [ %k1, %emit_wr ]
  %cur = phi i32 [ %cur0, %conv_loop ], [ %cur_next, %emit_wr ]
  %has_d = icmp ugt i32 %k, 0
  %has_sp = icmp ult i32 %cur, %cap_m1
  %cont = and i1 %has_d, %has_sp
  br i1 %cont, label %emit_wr, label %emit_done
emit_wr:
  %k1 = sub i32 %k, 1
  %k1_64 = zext i32 %k1 to i64
  %tp_r = getelementptr inbounds [24 x i8], ptr %tmp, i64 0, i64 %k1_64
  %ch = load i8, ptr %tp_r, align 1
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  %cur64 = zext i32 %cur to i64
  %dp = getelementptr inbounds i8, ptr %buf, i64 %cur64
  store i8 %ch, ptr %dp, align 1
  %cur_next = add i32 %cur, 1
  br label %emit_loop
emit_done:
  %buf_f = getelementptr inbounds i8, ptr %fs, i64 4
  %cur_f64 = zext i32 %cur to i64
  %np = getelementptr inbounds i8, ptr %buf_f, i64 %cur_f64
  store i8 0, ptr %np, align 1
  store i32 %cur, ptr %fs, align 4
  br label %done
done:
  ret void
}}

define internal void @__rts_fixed_str_push_u32(ptr %fs, i32 %cap, i32 %v) #0 {{
entry:
  %v64 = zext i32 %v to i64
  call void @__rts_fixed_str_push_u64(ptr %fs, i32 %cap, i64 %v64)
  ret void
}}

define internal void @__rts_fixed_str_push_i32(ptr %fs, i32 %cap, i32 %v) #0 {{
entry:
  %is_neg = icmp slt i32 %v, 0
  br i1 %is_neg, label %neg, label %pos
neg:
  %cur0 = load i32, ptr %fs, align 4
  %cap_m1 = sub i32 %cap, 1
  %has_sp = icmp ult i32 %cur0, %cap_m1
  br i1 %has_sp, label %wr_minus, label %done
wr_minus:
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  %c64 = zext i32 %cur0 to i64
  %mp = getelementptr inbounds i8, ptr %buf, i64 %c64
  store i8 45, ptr %mp, align 1
  %c1 = add i32 %cur0, 1
  store i32 %c1, ptr %fs, align 4
  %abs_v = sub i32 0, %v
  %a64 = zext i32 %abs_v to i64
  call void @__rts_fixed_str_push_u64(ptr %fs, i32 %cap, i64 %a64)
  br label %done
pos:
  %p64 = zext i32 %v to i64
  call void @__rts_fixed_str_push_u64(ptr %fs, i32 %cap, i64 %p64)
  br label %done
done:
  ret void
}}

define internal void @__rts_fixed_str_push_hex(ptr %fs, i32 %cap, i32 %v) #0 {{
entry:
  %cur0 = load i32, ptr %fs, align 4
  %cap_m1 = sub i32 %cap, 1
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  %ok0 = icmp ult i32 %cur0, %cap_m1
  br i1 %ok0, label %wr0, label %done
wr0:
  %c0_64 = zext i32 %cur0 to i64
  %p0 = getelementptr inbounds i8, ptr %buf, i64 %c0_64
  store i8 48, ptr %p0, align 1
  %c1 = add i32 %cur0, 1
  %ok1 = icmp ult i32 %c1, %cap_m1
  br i1 %ok1, label %wrx, label %fin_early
wrx:
  %c1_64 = zext i32 %c1 to i64
  %px = getelementptr inbounds i8, ptr %buf, i64 %c1_64
  store i8 120, ptr %px, align 1
  %c2 = add i32 %c1, 1
  br label %loop
fin_early:
  store i32 %c1, ptr %fs, align 4
  br label %done
loop:
  %nib_idx = phi i32 [ 0, %wrx ], [ %ni1, %wr_nib ]
  %cur = phi i32 [ %c2, %wrx ], [ %cur1, %wr_nib ]
  %more = icmp ult i32 %nib_idx, 8
  %sp = icmp ult i32 %cur, %cap_m1
  %cont = and i1 %more, %sp
  br i1 %cont, label %wr_nib, label %fin
wr_nib:
  %sh_m = sub i32 7, %nib_idx
  %sh = mul i32 %sh_m, 4
  %sv = lshr i32 %v, %sh
  %nib = and i32 %sv, 15
  %is_hi = icmp uge i32 %nib, 10
  %a_lo = add i32 %nib, 48
  %a_hi = add i32 %nib, 55
  %ch32 = select i1 %is_hi, i32 %a_hi, i32 %a_lo
  %ch8 = trunc i32 %ch32 to i8
  %cur64 = zext i32 %cur to i64
  %dp = getelementptr inbounds i8, ptr %buf, i64 %cur64
  store i8 %ch8, ptr %dp, align 1
  %ni1 = add i32 %nib_idx, 1
  %cur1 = add i32 %cur, 1
  br label %loop
fin:
  %cf64 = zext i32 %cur to i64
  %np = getelementptr inbounds i8, ptr %buf, i64 %cf64
  store i8 0, ptr %np, align 1
  store i32 %cur, ptr %fs, align 4
  br label %done
done:
  ret void
}}

define internal void @__rts_fixed_str_push_byte(ptr %fs, i32 %cap, i8 %ch) #0 {{
entry:
  %cur_len = load i32, ptr %fs, align 4
  %cap_m1 = sub i32 %cap, 1
  %has_space = icmp ult i32 %cur_len, %cap_m1
  br i1 %has_space, label %write, label %done
write:
  %buf = getelementptr inbounds i8, ptr %fs, i64 4
  %cur64 = zext i32 %cur_len to i64
  %dst = getelementptr inbounds i8, ptr %buf, i64 %cur64
  store i8 %ch, ptr %dst, align 1
  %next_len = add i32 %cur_len, 1
  %next64 = zext i32 %next_len to i64
  %nul = getelementptr inbounds i8, ptr %buf, i64 %next64
  store i8 0, ptr %nul, align 1
  store i32 %next_len, ptr %fs, align 4
  br label %done
done:
  ret void
}}

define internal void @__rts_idt_register(i8 %vec, ptr %handler) #0 {{
entry:
  %idx = zext i8 %vec to i64
  %gep = getelementptr inbounds [256 x ptr], ptr @__rts_idt_handlers, i64 0, i64 %idx
  store ptr %handler, ptr %gep, align 8
  ret void
}}

define internal void @__rts_fb_put_pixel(ptr %fb, i32 %x, i32 %y, i32 %argb) #0 {{
entry:
  %is_null = icmp eq ptr %fb, null
  br i1 %is_null, label %done, label %chk
chk:
  %bp_p = getelementptr inbounds %rts_framebuffer_t, ptr %fb, i32 0, i32 0
  %base = load ptr, ptr %bp_p, align 8
  %base_ok = icmp ne ptr %base, null
  %w_p = getelementptr inbounds %rts_framebuffer_t, ptr %fb, i32 0, i32 1
  %w = load i32, ptr %w_p, align 4
  %h_p = getelementptr inbounds %rts_framebuffer_t, ptr %fb, i32 0, i32 2
  %h = load i32, ptr %h_p, align 4
  %in_x = icmp ult i32 %x, %w
  %in_y = icmp ult i32 %y, %h
  %in_b0 = and i1 %base_ok, %in_x
  %in_b = and i1 %in_b0, %in_y
  br i1 %in_b, label %wr, label %done
wr:
  %pt_p = getelementptr inbounds %rts_framebuffer_t, ptr %fb, i32 0, i32 3
  %pitch = load i32, ptr %pt_p, align 4
  %y64 = zext i32 %y to i64
  %p64 = zext i32 %pitch to i64
  %row_off = mul i64 %y64, %p64
  %x64 = zext i32 %x to i64
  %x_bytes = mul i64 %x64, 4
  %off = add i64 %row_off, %x_bytes
  %px_p = getelementptr inbounds i8, ptr %base, i64 %off
  store volatile i32 %argb, ptr %px_p, align 4
  br label %done
done:
  ret void
}}

define internal void @__rts_fb_fill_rect(ptr %fb, i32 %x, i32 %y, i32 %w, i32 %h, i32 %argb) #0 {{
entry:
  %is_null = icmp eq ptr %fb, null
  br i1 %is_null, label %done, label %init
init:
  %bp_p = getelementptr inbounds %rts_framebuffer_t, ptr %fb, i32 0, i32 0
  %base = load ptr, ptr %bp_p, align 8
  %base_ok = icmp ne ptr %base, null
  %fw_p = getelementptr inbounds %rts_framebuffer_t, ptr %fb, i32 0, i32 1
  %fw = load i32, ptr %fw_p, align 4
  %fh_p = getelementptr inbounds %rts_framebuffer_t, ptr %fb, i32 0, i32 2
  %fh = load i32, ptr %fh_p, align 4
  %pt_p = getelementptr inbounds %rts_framebuffer_t, ptr %fb, i32 0, i32 3
  %pitch = load i32, ptr %pt_p, align 4
  br i1 %base_ok, label %row_cond, label %done
row_cond:
  %dy = phi i32 [ 0, %init ], [ %dy1, %row_next ]
  %dy_ok = icmp ult i32 %dy, %h
  %cy = add i32 %y, %dy
  %cy_ok = icmp ult i32 %cy, %fh
  %row_go = and i1 %dy_ok, %cy_ok
  br i1 %row_go, label %col_cond, label %done
col_cond:
  %dx = phi i32 [ 0, %row_cond ], [ %dx1, %col_body ]
  %dx_ok = icmp ult i32 %dx, %w
  %cx = add i32 %x, %dx
  %cx_ok = icmp ult i32 %cx, %fw
  %col_go = and i1 %dx_ok, %cx_ok
  br i1 %col_go, label %col_body, label %row_next
col_body:
  %y64 = zext i32 %cy to i64
  %p64 = zext i32 %pitch to i64
  %roff = mul i64 %y64, %p64
  %x64 = zext i32 %cx to i64
  %xb = mul i64 %x64, 4
  %off = add i64 %roff, %xb
  %px = getelementptr inbounds i8, ptr %base, i64 %off
  store volatile i32 %argb, ptr %px, align 4
  %dx1 = add i32 %dx, 1
  br label %col_cond
row_next:
  %dy1 = add i32 %dy, 1
  br label %row_cond
done:
  ret void
}}

"# ,
            bytes = arena_bytes
        ));
        match arch {
            BaremetalArch::X86_64 => {
                let gdt_code64 = 0x00AF_9A00_0000_FFFF_u64 as i64;
                let gdt_data64 = 0x00CF_9200_0000_FFFF_u64 as i64;
                let gdt_user_data64 = 0x00CF_F200_0000_FFFF_u64 as i64;
                let gdt_user_code64 = 0x00AF_FA00_0000_FFFF_u64 as i64;
                let tss_access_hi = 0x89_u64 << 40;
                out.push_str(&format!(
                    r#"%rts_idt_entry_t = type <{{ i16, i16, i8, i8, i16, i32, i32 }}>
@__rts_gdt64 = internal global [7 x i64] [i64 0, i64 {gdt_code64}, i64 {gdt_data64}, i64 {gdt_user_data64}, i64 {gdt_user_code64}, i64 0, i64 0], align 16
@__rts_gdtr = internal global <{{ i16, i64 }}> zeroinitializer, align 2
@__rts_tss64 = dso_local global [104 x i8] zeroinitializer, align 16
@__rts_gdt64_ap = internal global [7 x i64] [i64 0, i64 {gdt_code64}, i64 {gdt_data64}, i64 {gdt_user_data64}, i64 {gdt_user_code64}, i64 0, i64 0], align 16
@__rts_gdtr_ap = internal global <{{ i16, i64 }}> zeroinitializer, align 2
@__rts_tss64_ap = dso_local global [104 x i8] zeroinitializer, align 16
@__rts_ist1_stack = dso_local global [8192 x i8] zeroinitializer, align 16
@__rts_ap_ist1_stack = dso_local global [8192 x i8] zeroinitializer, align 16
@__rts_kernel_ring0_stack = dso_local global [16384 x i8] zeroinitializer, align 16
@__rts_ap_kstack = dso_local global [16384 x i8] zeroinitializer, align 16
@__rts_proc_kstacks = dso_local global [8 x [8192 x i8]] zeroinitializer, align 16
@__rts_percpu = dso_local global [2 x [8 x i64]] zeroinitializer, align 64
@__rts_active_kstack_top = dso_local global i64 0, align 8
@__rts_idt_table = internal global [256 x %rts_idt_entry_t] zeroinitializer, align 16
@__rts_idtr = internal global <{{ i16, i64 }}> zeroinitializer, align 2

define internal void @__rts_ap_init_cpu() #0 {{
entry:
  %ap_rsp0_p = getelementptr inbounds [16384 x i8], ptr @__rts_ap_kstack, i64 0, i64 16384
  %ap_rsp0 = ptrtoint ptr %ap_rsp0_p to i64
  %ap_tss_rsp0 = getelementptr inbounds [104 x i8], ptr @__rts_tss64_ap, i64 0, i64 4
  store i64 %ap_rsp0, ptr %ap_tss_rsp0, align 4
  %ap_ist1_p = getelementptr inbounds [8192 x i8], ptr @__rts_ap_ist1_stack, i64 0, i64 8192
  %ap_ist1 = ptrtoint ptr %ap_ist1_p to i64
  %ap_tss_ist1 = getelementptr inbounds [104 x i8], ptr @__rts_tss64_ap, i64 0, i64 36
  store i64 %ap_ist1, ptr %ap_tss_ist1, align 4
  %ap_tss_iopb = getelementptr inbounds [104 x i8], ptr @__rts_tss64_ap, i64 0, i64 102
  store i16 104, ptr %ap_tss_iopb, align 2
  %tb = ptrtoint ptr @__rts_tss64_ap to i64
  %b0 = and i64 %tb, 65535
  %s0 = shl i64 %b0, 16
  %sh16 = lshr i64 %tb, 16
  %b1 = and i64 %sh16, 255
  %s1 = shl i64 %b1, 32
  %sh24 = lshr i64 %tb, 24
  %b2 = and i64 %sh24, 255
  %s2 = shl i64 %b2, 56
  %t0 = or i64 103, %s0
  %t1 = or i64 %t0, %s1
  %t2 = or i64 %t1, {tss_access_hi}
  %tlo = or i64 %t2, %s2
  %thi = lshr i64 %tb, 32
  %g5 = getelementptr inbounds [7 x i64], ptr @__rts_gdt64_ap, i64 0, i64 5
  store i64 %tlo, ptr %g5, align 8
  %g6 = getelementptr inbounds [7 x i64], ptr @__rts_gdt64_ap, i64 0, i64 6
  store i64 %thi, ptr %g6, align 8
  %gb = ptrtoint ptr @__rts_gdt64_ap to i64
  %gl = getelementptr inbounds <{{ i16, i64 }}>, ptr @__rts_gdtr_ap, i32 0, i32 0
  store i16 55, ptr %gl, align 2
  %gp = getelementptr inbounds <{{ i16, i64 }}>, ptr @__rts_gdtr_ap, i32 0, i32 1
  store i64 %gb, ptr %gp, align 2
  call void asm sideeffect "lgdt ($0)\0Apushq $$0x08\0Aleaq 1f(%rip), %rax\0Apushq %rax\0Alretq\0A1:\0Amovw $$0x10, %ax\0Amovw %ax, %ds\0Amovw %ax, %es\0Amovw %ax, %ss\0Amovw %ax, %fs\0Amovw %ax, %gs\0Amovw $$0x28, %ax\0Altr %ax\0Alidt ($1)", "r,r,~{{rax}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}"(ptr @__rts_gdtr_ap, ptr @__rts_idtr)
  %pc1_0 = getelementptr inbounds [2 x [8 x i64]], ptr @__rts_percpu, i64 0, i64 1, i64 0
  store i64 %ap_rsp0, ptr %pc1_0, align 8
  %pc1_5 = getelementptr inbounds [2 x [8 x i64]], ptr @__rts_percpu, i64 0, i64 1, i64 5
  store i64 1, ptr %pc1_5, align 8
  %pc1_6 = getelementptr inbounds [2 x [8 x i64]], ptr @__rts_percpu, i64 0, i64 1, i64 6
  %ap_tss_rsp0_i = ptrtoint ptr %ap_tss_rsp0 to i64
  store i64 %ap_tss_rsp0_i, ptr %pc1_6, align 8
  %gs1 = ptrtoint ptr %pc1_0 to i64
  %gs1_lo = trunc i64 %gs1 to i32
  %gs1_shr = lshr i64 %gs1, 32
  %gs1_hi = trunc i64 %gs1_shr to i32
  call void asm sideeffect "wrmsr", "{{ecx}},{{eax}},{{edx}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}"(i32 -1073741567, i32 %gs1_lo, i32 %gs1_hi)
  call void asm sideeffect "movl $$0xC0000080, %ecx\0Ardmsr\0Aorl $$2049, %eax\0Awrmsr", "~{{eax}},~{{ecx}},~{{edx}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}"()
  call void asm sideeffect "wrmsr", "{{ecx}},{{eax}},{{edx}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}"(i32 -1073741695, i32 0, i32 1245192)
  %lstar = ptrtoint ptr @__rts_syscall_entry to i64
  %lstar_lo = trunc i64 %lstar to i32
  %lstar_shr = lshr i64 %lstar, 32
  %lstar_hi = trunc i64 %lstar_shr to i32
  call void asm sideeffect "wrmsr", "{{ecx}},{{eax}},{{edx}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}"(i32 -1073741694, i32 %lstar_lo, i32 %lstar_hi)
  call void asm sideeffect "wrmsr", "{{ecx}},{{eax}},{{edx}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}"(i32 -1073741692, i32 512, i32 0)
  ret void
}}

define internal void @__rts_idt_load() #0 {{
entry:
  %rsp0_ptr = getelementptr inbounds [16384 x i8], ptr @__rts_kernel_ring0_stack, i64 0, i64 16384
  %rsp0_top = ptrtoint ptr %rsp0_ptr to i64
  %tss_rsp0_p = getelementptr inbounds [104 x i8], ptr @__rts_tss64, i64 0, i64 4
  store i64 %rsp0_top, ptr %tss_rsp0_p, align 4
  store volatile i64 %rsp0_top, ptr @__rts_active_kstack_top, align 8
  %ist1_ptr = getelementptr inbounds [8192 x i8], ptr @__rts_ist1_stack, i64 0, i64 8192
  %ist1_top = ptrtoint ptr %ist1_ptr to i64
  %tss_ist1_p = getelementptr inbounds [104 x i8], ptr @__rts_tss64, i64 0, i64 36
  store i64 %ist1_top, ptr %tss_ist1_p, align 4
  %tss_iopb_p = getelementptr inbounds [104 x i8], ptr @__rts_tss64, i64 0, i64 102
  store i16 104, ptr %tss_iopb_p, align 2
  %tss_base = ptrtoint ptr @__rts_tss64 to i64
  %b0_15 = and i64 %tss_base, 65535
  %s0 = shl i64 %b0_15, 16
  %sh16 = lshr i64 %tss_base, 16
  %b16_23 = and i64 %sh16, 255
  %s1 = shl i64 %b16_23, 32
  %sh24 = lshr i64 %tss_base, 24
  %b24_31 = and i64 %sh24, 255
  %s2 = shl i64 %b24_31, 56
  %t0 = or i64 103, %s0
  %t1 = or i64 %t0, %s1
  %t2 = or i64 %t1, {tss_access_hi}
  %tss_lo = or i64 %t2, %s2
  %tss_hi = lshr i64 %tss_base, 32
  %gdt_5 = getelementptr inbounds [7 x i64], ptr @__rts_gdt64, i64 0, i64 5
  store i64 %tss_lo, ptr %gdt_5, align 8
  %gdt_6 = getelementptr inbounds [7 x i64], ptr @__rts_gdt64, i64 0, i64 6
  store i64 %tss_hi, ptr %gdt_6, align 8
  %gdt_base = ptrtoint ptr @__rts_gdt64 to i64
  %gdtr_lim = getelementptr inbounds <{{ i16, i64 }}>, ptr @__rts_gdtr, i32 0, i32 0
  store i16 55, ptr %gdtr_lim, align 2
  %gdtr_base = getelementptr inbounds <{{ i16, i64 }}>, ptr @__rts_gdtr, i32 0, i32 1
  store i64 %gdt_base, ptr %gdtr_base, align 2
  call void asm sideeffect "lgdt ($0)\0Apushq $$0x08\0Aleaq 1f(%rip), %rax\0Apushq %rax\0Alretq\0A1:\0Amovw $$0x10, %ax\0Amovw %ax, %ds\0Amovw %ax, %es\0Amovw %ax, %ss\0Amovw %ax, %fs\0Amovw %ax, %gs\0Amovw $$0x28, %ax\0Altr %ax", "r,~{{rax}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}"(ptr @__rts_gdtr)
  %pc0_0 = getelementptr inbounds [2 x [8 x i64]], ptr @__rts_percpu, i64 0, i64 0, i64 0
  store i64 %rsp0_top, ptr %pc0_0, align 8
  %pc0_5 = getelementptr inbounds [2 x [8 x i64]], ptr @__rts_percpu, i64 0, i64 0, i64 5
  store i64 0, ptr %pc0_5, align 8
  %pc0_6 = getelementptr inbounds [2 x [8 x i64]], ptr @__rts_percpu, i64 0, i64 0, i64 6
  %bsp_tss_rsp0_i = ptrtoint ptr %tss_rsp0_p to i64
  store i64 %bsp_tss_rsp0_i, ptr %pc0_6, align 8
  %gs0 = ptrtoint ptr %pc0_0 to i64
  %gs0_lo = trunc i64 %gs0 to i32
  %gs0_shr = lshr i64 %gs0, 32
  %gs0_hi = trunc i64 %gs0_shr to i32
  call void asm sideeffect "wrmsr", "{{ecx}},{{eax}},{{edx}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}"(i32 -1073741567, i32 %gs0_lo, i32 %gs0_hi)
  br label %idt_loop
idt_loop:
  %i = phi i64 [ 0, %entry ], [ %i_next, %idt_next ]
  %cond = icmp ult i64 %i, 256
  br i1 %cond, label %idt_body, label %idt_done
idt_body:
  %hp = getelementptr inbounds [256 x ptr], ptr @__rts_idt_handlers, i64 0, i64 %i
  %h = load ptr, ptr %hp, align 8
  %ok = icmp ne ptr %h, null
  br i1 %ok, label %idt_set, label %idt_next
idt_set:
  %addr = ptrtoint ptr %h to i64
  %lo = trunc i64 %addr to i16
  %shr16 = lshr i64 %addr, 16
  %mid = trunc i64 %shr16 to i16
  %shr32 = lshr i64 %addr, 32
  %hi = trunc i64 %shr32 to i32
  %ent = getelementptr inbounds [256 x %rts_idt_entry_t], ptr @__rts_idt_table, i64 0, i64 %i
  %f0 = getelementptr inbounds %rts_idt_entry_t, ptr %ent, i32 0, i32 0
  store i16 %lo, ptr %f0, align 2
  %f1 = getelementptr inbounds %rts_idt_entry_t, ptr %ent, i32 0, i32 1
  store i16 8, ptr %f1, align 2
  %is_df = icmp eq i64 %i, 8
  %ist_val = select i1 %is_df, i8 1, i8 0
  %f2 = getelementptr inbounds %rts_idt_entry_t, ptr %ent, i32 0, i32 2
  store i8 %ist_val, ptr %f2, align 1
  %f3 = getelementptr inbounds %rts_idt_entry_t, ptr %ent, i32 0, i32 3
  store i8 -114, ptr %f3, align 1
  %f4 = getelementptr inbounds %rts_idt_entry_t, ptr %ent, i32 0, i32 4
  store i16 %mid, ptr %f4, align 2
  %f5 = getelementptr inbounds %rts_idt_entry_t, ptr %ent, i32 0, i32 5
  store i32 %hi, ptr %f5, align 4
  %f6 = getelementptr inbounds %rts_idt_entry_t, ptr %ent, i32 0, i32 6
  store i32 0, ptr %f6, align 4
  br label %idt_next
idt_next:
  %i_next = add i64 %i, 1
  br label %idt_loop, !llvm.loop !0
idt_done:
  %idt_base = ptrtoint ptr @__rts_idt_table to i64
  %idtr_lim = getelementptr inbounds <{{ i16, i64 }}>, ptr @__rts_idtr, i32 0, i32 0
  store i16 4095, ptr %idtr_lim, align 2
  %idtr_base = getelementptr inbounds <{{ i16, i64 }}>, ptr @__rts_idtr, i32 0, i32 1
  store i64 %idt_base, ptr %idtr_base, align 2
  call void asm sideeffect "lidt ($0)", "r,~{{memory}}"(ptr @__rts_idtr)
  store volatile i8 1, ptr @__rts_idt_loaded_flag, align 1
  ret void
}}

"#
                ));
            }
            BaremetalArch::Aarch64 => {
                out.push_str(
                    r#"define internal void @__rts_idt_load() #0 {
entry:
  store volatile i8 1, ptr @__rts_idt_loaded_flag, align 1
  ret void
}

"#,
                );
            }
            BaremetalArch::UserspaceX86_64 => {}
        }
        match arch {
            BaremetalArch::X86_64 => {
                out.push_str(
                    r#"@__rts_task_rsp = internal global [16 x i64] zeroinitializer, align 16

define internal i64 @__rts_prepare_task_stack(i32 %slot, i64 %stack_top, ptr %entry_fn) #0 {
entry:
  %bad = icmp uge i32 %slot, 16
  br i1 %bad, label %fail, label %ok
ok:
  %aligned = and i64 %stack_top, -16
  %entry_addr = ptrtoint ptr %entry_fn to i64
  %a8 = sub i64 %aligned, 8
  %p8 = inttoptr i64 %a8 to ptr
  store i64 0, ptr %p8, align 8
  %a16 = sub i64 %aligned, 16
  %p16 = inttoptr i64 %a16 to ptr
  store i64 %entry_addr, ptr %p16, align 8
  %a24 = sub i64 %aligned, 24
  %p24 = inttoptr i64 %a24 to ptr
  store i64 0, ptr %p24, align 8
  %a32 = sub i64 %aligned, 32
  %p32 = inttoptr i64 %a32 to ptr
  store i64 0, ptr %p32, align 8
  %a40 = sub i64 %aligned, 40
  %p40 = inttoptr i64 %a40 to ptr
  store i64 0, ptr %p40, align 8
  %a48 = sub i64 %aligned, 48
  %p48 = inttoptr i64 %a48 to ptr
  store i64 0, ptr %p48, align 8
  %a56 = sub i64 %aligned, 56
  %p56 = inttoptr i64 %a56 to ptr
  store i64 0, ptr %p56, align 8
  %a64 = sub i64 %aligned, 64
  %p64 = inttoptr i64 %a64 to ptr
  store i64 0, ptr %p64, align 8
  %a72 = sub i64 %aligned, 72
  %p72 = inttoptr i64 %a72 to ptr
  store i64 514, ptr %p72, align 8
  %s64 = zext i32 %slot to i64
  %sp_slot = getelementptr inbounds [16 x i64], ptr @__rts_task_rsp, i64 0, i64 %s64
  store i64 %a72, ptr %sp_slot, align 8
  ret i64 %a72
fail:
  ret i64 0
}

define internal void @__rts_switch_task(ptr %from_p, ptr %to_p) #1 {
entry:
  call void asm sideeffect "pushq %rbx\0Apushq %rbp\0Apushq %r12\0Apushq %r13\0Apushq %r14\0Apushq %r15\0Apushfq\0Amovq %rsp, (%rdi)\0Amovq (%rsi), %rsp\0Apopfq\0Apopq %r15\0Apopq %r14\0Apopq %r13\0Apopq %r12\0Apopq %rbp\0Apopq %rbx\0Aretq", ""()
  unreachable
}

define internal void @__rts_cpu_switch_task(i32 %from_slot, i32 %to_slot) #0 {
entry:
  %f_bad = icmp uge i32 %from_slot, 16
  %t_bad = icmp uge i32 %to_slot, 16
  %same = icmp eq i32 %from_slot, %to_slot
  %b0 = or i1 %f_bad, %t_bad
  %bad = or i1 %b0, %same
  br i1 %bad, label %done, label %do_sw
do_sw:
  %f64 = zext i32 %from_slot to i64
  %t64 = zext i32 %to_slot to i64
  %fp = getelementptr inbounds [16 x i64], ptr @__rts_task_rsp, i64 0, i64 %f64
  %tp = getelementptr inbounds [16 x i64], ptr @__rts_task_rsp, i64 0, i64 %t64
  call void @__rts_switch_task(ptr %fp, ptr %tp)
  br label %done
done:
  ret void
}

@__rts_syscall_fn_ptr = dso_local global ptr null, align 8
@__rts_user_rsp_save = dso_local global i64 0, align 8
@__rts_ring0_return_rsp = dso_local global i64 0, align 8
@__rts_user_exit_flag = dso_local global i64 0, align 8
@__rts_active_syscall_frame = dso_local global i64 0, align 8

define internal void @__rts_syscall_entry() #1 {
entry:
  call void asm sideeffect "movq %rsp, %gs:8\0Amovq %gs:0, %rsp\0Apushq $$0x1B\0Apushq %gs:8\0Apushq %r11\0Apushq $$0x23\0Apushq %rcx\0Apushq %rax\0Apushq %rbx\0Apushq %rcx\0Apushq %rdx\0Apushq %rsi\0Apushq %rdi\0Apushq %rbp\0Apushq %r8\0Apushq %r9\0Apushq %r10\0Apushq %r11\0Apushq %r12\0Apushq %r13\0Apushq %r14\0Apushq %r15\0Amovq %rsp, %gs:32\0Amovq %rdx, %rcx\0Amovq %rsi, %rdx\0Amovq %rdi, %rsi\0Amovq %rax, %rdi\0Amovq __rts_syscall_fn_ptr(%rip), %rax\0Acallq *%rax\0Acmpq $$0, %gs:24\0Ajne 2f\0Apopq %r15\0Apopq %r14\0Apopq %r13\0Apopq %r12\0Apopq %r11\0Apopq %r10\0Apopq %r9\0Apopq %r8\0Apopq %rbp\0Apopq %rdi\0Apopq %rsi\0Apopq %rdx\0Apopq %rcx\0Apopq %rbx\0Amovq 8(%rsp), %rcx\0Amovq 24(%rsp), %r11\0Apushq %rdx\0Amovq %rcx, %rdx\0Ashrq $$47, %rdx\0Acmpq $$0, %rdx\0Apopq %rdx\0Ajne 3f\0Amovq 32(%rsp), %rsp\0Asysretq\0A3:\0Amovq $$-14, %rax\0A2:\0Amovq $$0, %gs:24\0Amovq %gs:16, %rsp\0Apopfq\0Apopq %r15\0Apopq %r14\0Apopq %r13\0Apopq %r12\0Apopq %rbp\0Apopq %rbx\0Aretq", ""()
  unreachable
}

define internal i64 @__rts_syscall_frame_rsp() #0 {
entry:
  %v = call i64 asm sideeffect "movq %gs:32, $0", "=r"()
  ret i64 %v
}

define internal void @__rts_init_syscall(ptr %handler) #0 {
entry:
  store volatile ptr %handler, ptr @__rts_syscall_fn_ptr, align 8
  store volatile i64 0, ptr @__rts_user_exit_flag, align 8
  store volatile i64 0, ptr @__rts_user_rsp_save, align 8
  store volatile i64 0, ptr @__rts_ring0_return_rsp, align 8
  store volatile i64 0, ptr @__rts_active_syscall_frame, align 8
  %akt_cur = load volatile i64, ptr @__rts_active_kstack_top, align 8
  %akt_zero = icmp eq i64 %akt_cur, 0
  br i1 %akt_zero, label %set_def_akt, label %cont_init
set_def_akt:
  %def_kp = getelementptr inbounds [16384 x i8], ptr @__rts_kernel_ring0_stack, i64 0, i64 16384
  %def_kv = ptrtoint ptr %def_kp to i64
  store volatile i64 %def_kv, ptr @__rts_active_kstack_top, align 8
  br label %cont_init
cont_init:
  call void asm sideeffect "movl $$0xC0000080, %ecx\0Ardmsr\0Aorl $$1, %eax\0Awrmsr", "~{eax},~{ecx},~{edx},~{memory},~{dirflag},~{fpsr},~{flags}"()
  call void asm sideeffect "wrmsr", "{ecx},{eax},{edx},~{memory},~{dirflag},~{fpsr},~{flags}"(i32 -1073741695, i32 0, i32 1245192)
  %lstar = ptrtoint ptr @__rts_syscall_entry to i64
  %lstar_lo = trunc i64 %lstar to i32
  %lstar_shr = lshr i64 %lstar, 32
  %lstar_hi = trunc i64 %lstar_shr to i32
  call void asm sideeffect "wrmsr", "{ecx},{eax},{edx},~{memory},~{dirflag},~{fpsr},~{flags}"(i32 -1073741694, i32 %lstar_lo, i32 %lstar_hi)
  call void asm sideeffect "wrmsr", "{ecx},{eax},{edx},~{memory},~{dirflag},~{fpsr},~{flags}"(i32 -1073741692, i32 512, i32 0)
  ret void
}

define internal i64 @__rts_enter_ring3(i64 %user_rip, i64 %user_rsp) #1 {
entry:
  call void asm sideeffect "pushq %rbx\0Apushq %rbp\0Apushq %r12\0Apushq %r13\0Apushq %r14\0Apushq %r15\0Apushfq\0Amovq %rsp, %gs:16\0Amovq $$0, %gs:24\0Apushq $$0x1B\0Apushq %rsi\0Apushq $$0x202\0Apushq $$0x23\0Apushq %rdi\0Axorl %eax, %eax\0Axorl %ebx, %ebx\0Axorl %ecx, %ecx\0Axorl %edx, %edx\0Axorl %esi, %esi\0Axorl %edi, %edi\0Axorl %ebp, %ebp\0Axorl %r8d, %r8d\0Axorl %r9d, %r9d\0Axorl %r10d, %r10d\0Axorl %r11d, %r11d\0Axorl %r12d, %r12d\0Axorl %r13d, %r13d\0Axorl %r14d, %r14d\0Axorl %r15d, %r15d\0Airetq", ""()
  unreachable
}

define internal void @__rts_finish_user_mode() #0 {
entry:
  call void asm sideeffect "movq $$1, %gs:24", "~{memory}"()
  ret void
}

define internal void @__rts_set_kernel_stack(i64 %top) #0 {
entry:
  call void asm sideeffect "movq $0, %gs:0\0Amovq %gs:48, %rax\0Amovq $0, (%rax)", "r,~{rax},~{memory}"(i64 %top)
  ret void
}

define internal i64 @__rts_proc_kstack_top(i32 %slot) #0 {
entry:
  %ok = icmp ult i32 %slot, 8
  br i1 %ok, label %per_proc, label %kern_def
per_proc:
  %s64 = zext i32 %slot to i64
  %p = getelementptr inbounds [8 x [8192 x i8]], ptr @__rts_proc_kstacks, i64 0, i64 %s64, i64 8192
  %v = ptrtoint ptr %p to i64
  ret i64 %v
kern_def:
  %kp = getelementptr inbounds [16384 x i8], ptr @__rts_kernel_ring0_stack, i64 0, i64 16384
  %kv = ptrtoint ptr %kp to i64
  ret i64 %kv
}

define internal i64 @__rts_prepare_user_frame(i32 %slot, i64 %rip, i64 %rsp) #0 {
entry:
  %top = call i64 @__rts_proc_kstack_top(i32 %slot)
  %frame = sub i64 %top, 160
  %fp = inttoptr i64 %frame to ptr
  call void @llvm.memset.p0.i64(ptr %fp, i8 0, i64 120, i1 false)
  %p_rip = getelementptr inbounds i8, ptr %fp, i64 120
  store i64 %rip, ptr %p_rip, align 8
  %p_cs = getelementptr inbounds i8, ptr %fp, i64 128
  store i64 35, ptr %p_cs, align 8
  %p_rflags = getelementptr inbounds i8, ptr %fp, i64 136
  store i64 514, ptr %p_rflags, align 8
  %p_rsp = getelementptr inbounds i8, ptr %fp, i64 144
  store i64 %rsp, ptr %p_rsp, align 8
  %p_ss = getelementptr inbounds i8, ptr %fp, i64 152
  store i64 27, ptr %p_ss, align 8
  ret i64 %frame
}

define internal i64 @__rts_run_user_frame(i64 %frame_rsp) #1 {
entry:
  call void asm sideeffect "pushq %rbx\0Apushq %rbp\0Apushq %r12\0Apushq %r13\0Apushq %r14\0Apushq %r15\0Apushfq\0Amovq %rsp, %gs:16\0Amovq $$0, %gs:24\0Amovq %rdi, %rsp\0Apopq %r15\0Apopq %r14\0Apopq %r13\0Apopq %r12\0Apopq %r11\0Apopq %r10\0Apopq %r9\0Apopq %r8\0Apopq %rbp\0Apopq %rdi\0Apopq %rsi\0Apopq %rdx\0Apopq %rcx\0Apopq %rbx\0Apopq %rax\0Airetq", ""()
  unreachable
}

define internal void @__rts_resume_user_frame(i64 %frame_rsp) #1 {
entry:
  call void asm sideeffect "movq %rdi, %rsp\0Apopq %r15\0Apopq %r14\0Apopq %r13\0Apopq %r12\0Apopq %r11\0Apopq %r10\0Apopq %r9\0Apopq %r8\0Apopq %rbp\0Apopq %rdi\0Apopq %rsi\0Apopq %rdx\0Apopq %rcx\0Apopq %rbx\0Apopq %rax\0Airetq", ""()
  unreachable
}

"#,
                );
            }
            BaremetalArch::Aarch64 => {
                out.push_str(
                    r#"@__rts_task_rsp = internal global [16 x i64] zeroinitializer, align 16

define internal i64 @__rts_prepare_task_stack(i32 %slot, i64 %stack_top, ptr %entry_fn) #0 {
entry:
  ret i64 %stack_top
}

define internal void @__rts_cpu_switch_task(i32 %from_slot, i32 %to_slot) #0 {
entry:
  ret void
}

define internal void @__rts_init_syscall(ptr %handler) #0 {
entry:
  ret void
}

define internal i64 @__rts_enter_ring3(i64 %user_rip, i64 %user_rsp) #0 {
entry:
  ret i64 0
}

define internal void @__rts_finish_user_mode() #0 {
entry:
  ret void
}

define internal void @__rts_set_kernel_stack(i64 %top) #0 {
entry:
  ret void
}

define internal i64 @__rts_proc_kstack_top(i32 %slot) #0 {
entry:
  ret i64 0
}

define internal i64 @__rts_prepare_user_frame(i32 %slot, i64 %rip, i64 %rsp) #0 {
entry:
  ret i64 0
}

define internal i64 @__rts_run_user_frame(i64 %frame_rsp) #0 {
entry:
  ret i64 0
}

define internal void @__rts_resume_user_frame(i64 %frame_rsp) #0 {
entry:
  ret void
}

define internal i64 @__rts_syscall_frame_rsp() #0 {
entry:
  ret i64 0
}

"#,
                );
            }
            BaremetalArch::UserspaceX86_64 => {}
        }
        out.push_str(
            r#"define internal void @__rts_zero_phys_page(i64 %hhdm, i64 %phys) #0 {
entry:
  %va = add i64 %hhdm, %phys
  %base = inttoptr i64 %va to ptr
  br label %cond
cond:
  %i = phi i64 [ 0, %entry ], [ %i1, %body ]
  %ok = icmp ult i64 %i, 512
  br i1 %ok, label %body, label %done
body:
  %gep = getelementptr inbounds i64, ptr %base, i64 %i
  store volatile i64 0, ptr %gep, align 8
  %i1 = add i64 %i, 1
  br label %cond, !llvm.loop !0
done:
  ret void
}

define dso_local ptr @memcpy(ptr %dest, ptr %src, i64 %n) #0 {
entry:
  br label %cond
cond:
  %i = phi i64 [ 0, %entry ], [ %i1, %body ]
  %ok = icmp ult i64 %i, %n
  br i1 %ok, label %body, label %done
body:
  %sp = getelementptr inbounds i8, ptr %src, i64 %i
  %b = load i8, ptr %sp, align 1
  %dp = getelementptr inbounds i8, ptr %dest, i64 %i
  store i8 %b, ptr %dp, align 1
  %i1 = add i64 %i, 1
  br label %cond, !llvm.loop !0
done:
  ret ptr %dest
}

define dso_local ptr @memset(ptr %s, i32 %c, i64 %n) #0 {
entry:
  %b = trunc i32 %c to i8
  br label %cond
cond:
  %i = phi i64 [ 0, %entry ], [ %i1, %body ]
  %ok = icmp ult i64 %i, %n
  br i1 %ok, label %body, label %done
body:
  %dp = getelementptr inbounds i8, ptr %s, i64 %i
  store i8 %b, ptr %dp, align 1
  %i1 = add i64 %i, 1
  br label %cond, !llvm.loop !0
done:
  ret ptr %s
}

define dso_local ptr @memmove(ptr %dest, ptr %src, i64 %n) #0 {
entry:
  %fwd = icmp ult ptr %dest, %src
  br i1 %fwd, label %fwd_cond, label %bwd_cond
fwd_cond:
  %i = phi i64 [ 0, %entry ], [ %i1, %fwd_body ]
  %f_ok = icmp ult i64 %i, %n
  br i1 %f_ok, label %fwd_body, label %done
fwd_body:
  %f_sp = getelementptr inbounds i8, ptr %src, i64 %i
  %f_b = load i8, ptr %f_sp, align 1
  %f_dp = getelementptr inbounds i8, ptr %dest, i64 %i
  store i8 %f_b, ptr %f_dp, align 1
  %i1 = add i64 %i, 1
  br label %fwd_cond, !llvm.loop !0
bwd_cond:
  %rem = phi i64 [ %n, %entry ], [ %rem1, %bwd_body ]
  %b_ok = icmp ugt i64 %rem, 0
  br i1 %b_ok, label %bwd_body, label %done
bwd_body:
  %rem1 = sub i64 %rem, 1
  %b_sp = getelementptr inbounds i8, ptr %src, i64 %rem1
  %b_b = load i8, ptr %b_sp, align 1
  %b_dp = getelementptr inbounds i8, ptr %dest, i64 %rem1
  store i8 %b_b, ptr %b_dp, align 1
  br label %bwd_cond, !llvm.loop !0
done:
  ret ptr %dest
}

define dso_local i32 @memcmp(ptr %s1, ptr %s2, i64 %n) #0 {
entry:
  br label %cond
cond:
  %i = phi i64 [ 0, %entry ], [ %i1, %next ]
  %ok = icmp ult i64 %i, %n
  br i1 %ok, label %body, label %eq_ret
body:
  %p1 = getelementptr inbounds i8, ptr %s1, i64 %i
  %p2 = getelementptr inbounds i8, ptr %s2, i64 %i
  %a = load i8, ptr %p1, align 1
  %b = load i8, ptr %p2, align 1
  %ne = icmp ne i8 %a, %b
  br i1 %ne, label %diff_ret, label %next
next:
  %i1 = add i64 %i, 1
  br label %cond, !llvm.loop !0
diff_ret:
  %a32 = zext i8 %a to i32
  %b32 = zext i8 %b to i32
  %d = sub i32 %a32, %b32
  ret i32 %d
eq_ret:
  ret i32 0
}

"#,
        );
    }

    fn hal_cap_llvm_struct_ty(kind: &CapabilityKind) -> &'static str {
        match kind {
            CapabilityKind::WindowHost => "%rts_window_host_t",
            CapabilityKind::InputDevice => "%rts_input_device_t",
            CapabilityKind::FileSystem => "%rts_filesystem_t",
            CapabilityKind::AudioDevice => "%rts_audio_device_t",
            CapabilityKind::AudioInput => "%rts_audio_input_t",
            CapabilityKind::Network => "%rts_network_socket_t",
            CapabilityKind::Clock => "%rts_monotonic_clock_t",
            CapabilityKind::ScopedArena(_) | CapabilityKind::ReadScopedArena(_) => "%rts_arena_t",
            CapabilityKind::Framebuffer => "%rts_framebuffer_t",
            _ => "i64",
        }
    }

    fn lower_hal_method_call(
        out: &mut String,
        ctx: &mut LlvmLoweringCtx,
        kind: &CapabilityKind,
        cap_ptr: &str,
        base_addr: u64,
        method: &str,
        args: &[Expr],
    ) -> Option<(String, String)> {
        let lower_slice_arg = |out: &mut String, ctx: &mut LlvmLoweringCtx, arg: &Expr| -> String {
            Self::resolve_slice_value_and_elem(out, arg, ctx)
                .map(|(s, _)| s)
                .unwrap_or_else(|| Self::lower_expr(out, arg, ctx, Some("%rts_slice_t")).0)
        };
        match (kind, method) {
            (
                CapabilityKind::ScopedArena(_) | CapabilityKind::ReadScopedArena(_),
                "used_bytes",
            ) => {
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i64 @__rts_arena_used_bytes(ptr {})\n",
                    r, cap_ptr
                ));
                Some((r, "i64".to_string()))
            }
            (
                CapabilityKind::ScopedArena(_) | CapabilityKind::ReadScopedArena(_),
                "capacity_bytes",
            ) => {
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i64 @__rts_arena_capacity_bytes(ptr {})\n",
                    r, cap_ptr
                ));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::WindowHost, "open_fullscreen") if args.len() == 3 => {
                let (tv, tt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let tc = Self::coerce_scalar(out, ctx, &tv, &tt, "ptr");
                let (wv, wt) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                let wc = Self::coerce_scalar(out, ctx, &wv, &wt, "i32");
                let (hv, ht) = Self::lower_expr(out, &args[2], ctx, Some("i32"));
                let hc = Self::coerce_scalar(out, ctx, &hv, &ht, "i32");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_window_open_fullscreen(ptr {}, ptr {}, i32 {}, i32 {})\n",
                    r, cap_ptr, tc, wc, hc
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::WindowHost, "open_windowed") if args.len() == 3 => {
                let (tv, tt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let tc = Self::coerce_scalar(out, ctx, &tv, &tt, "ptr");
                let (wv, wt) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                let wc = Self::coerce_scalar(out, ctx, &wv, &wt, "i32");
                let (hv, ht) = Self::lower_expr(out, &args[2], ctx, Some("i32"));
                let hc = Self::coerce_scalar(out, ctx, &hv, &ht, "i32");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_window_open_windowed(ptr {}, ptr {}, i32 {}, i32 {})\n",
                    r, cap_ptr, tc, wc, hc
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::WindowHost, "open_headless") if args.len() == 3 => {
                let (wv, wt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let wc = Self::coerce_scalar(out, ctx, &wv, &wt, "i32");
                let (hv, ht) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                let hc = Self::coerce_scalar(out, ctx, &hv, &ht, "i32");
                let (fv, ft) = Self::lower_expr(out, &args[2], ctx, Some("i32"));
                let fc = Self::coerce_scalar(out, ctx, &fv, &ft, "i32");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_window_open_headless(ptr {}, i32 {}, i32 {}, i32 {})\n",
                    r, cap_ptr, wc, hc, fc
                ));
                Some((r, "i1".to_string()))
            }
            (
                CapabilityKind::WindowHost,
                "set_fullscreen"
                | "set_cursor_locked"
                | "set_cursor_visible"
                | "set_raw_mouse_input",
            ) if args.len() == 1 => {
                let (bv, bt) = Self::lower_expr(out, &args[0], ctx, Some("i1"));
                let bc = Self::ensure_i1(out, ctx, &bv, &bt);
                out.push_str(&format!(
                    "  call void @__rts_window_{}(ptr {}, i1 {})\n",
                    method, cap_ptr, bc
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::WindowHost, "width") => {
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_window_width(ptr {})\n",
                    r, cap_ptr
                ));
                Some((r, "i32".to_string()))
            }
            (CapabilityKind::WindowHost, "height") => {
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_window_height(ptr {})\n",
                    r, cap_ptr
                ));
                Some((r, "i32".to_string()))
            }
            (CapabilityKind::WindowHost, "poll_events") => {
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_window_poll_events(ptr {})\n",
                    r, cap_ptr
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::WindowHost, "present_rgba") if args.len() == 1 => {
                let sv = lower_slice_arg(out, ctx, &args[0]);
                out.push_str(&format!(
                    "  call void @__rts_window_present_rgba(ptr {}, %rts_slice_t {})\n",
                    cap_ptr, sv
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::WindowHost, "draw_text") if args.len() == 4 => {
                let (xv, xt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let xc = Self::coerce_scalar(out, ctx, &xv, &xt, "i32");
                let (yv, yt) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                let yc = Self::coerce_scalar(out, ctx, &yv, &yt, "i32");
                let (cv, ct) = Self::lower_expr(out, &args[2], ctx, Some("i32"));
                let cc = Self::coerce_scalar(out, ctx, &cv, &ct, "i32");
                let (tv, tt) = Self::lower_expr(out, &args[3], ctx, Some("ptr"));
                let tc = Self::coerce_scalar(out, ctx, &tv, &tt, "ptr");
                out.push_str(&format!(
                    "  call void @__rts_window_draw_text(ptr {}, i32 {}, i32 {}, i32 {}, ptr {})\n",
                    cap_ptr, xc, yc, cc, tc
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::WindowHost, "draw_rect") if args.len() == 5 => {
                let (xv, xt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let xc = Self::coerce_scalar(out, ctx, &xv, &xt, "i32");
                let (yv, yt) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                let yc = Self::coerce_scalar(out, ctx, &yv, &yt, "i32");
                let (wv, wt) = Self::lower_expr(out, &args[2], ctx, Some("i32"));
                let wc = Self::coerce_scalar(out, ctx, &wv, &wt, "i32");
                let (hv, ht) = Self::lower_expr(out, &args[3], ctx, Some("i32"));
                let hc = Self::coerce_scalar(out, ctx, &hv, &ht, "i32");
                let (cv, ct) = Self::lower_expr(out, &args[4], ctx, Some("i32"));
                let cc = Self::coerce_scalar(out, ctx, &cv, &ct, "i32");
                out.push_str(&format!(
                    "  call void @__rts_window_draw_rect(ptr {}, i32 {}, i32 {}, i32 {}, i32 {}, i32 {})\n",
                    cap_ptr, xc, yc, wc, hc, cc
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::WindowHost, "draw_text_scaled") if args.len() == 5 => {
                let (xv, xt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let xc = Self::coerce_scalar(out, ctx, &xv, &xt, "i32");
                let (yv, yt) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                let yc = Self::coerce_scalar(out, ctx, &yv, &yt, "i32");
                let (sv, st) = Self::lower_expr(out, &args[2], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let (cv, ct) = Self::lower_expr(out, &args[3], ctx, Some("i32"));
                let cc = Self::coerce_scalar(out, ctx, &cv, &ct, "i32");
                let (tv, tt) = Self::lower_expr(out, &args[4], ctx, Some("ptr"));
                let tc = Self::coerce_scalar(out, ctx, &tv, &tt, "ptr");
                out.push_str(&format!(
                    "  call void @__rts_window_draw_text_scaled(ptr {}, i32 {}, i32 {}, i32 {}, i32 {}, ptr {})\n",
                    cap_ptr, xc, yc, sc, cc, tc
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::WindowHost, "draw_blit_rgba") if args.len() == 5 => {
                let (xv, xt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let xc = Self::coerce_scalar(out, ctx, &xv, &xt, "i32");
                let (yv, yt) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                let yc = Self::coerce_scalar(out, ctx, &yv, &yt, "i32");
                let (wv, wt) = Self::lower_expr(out, &args[2], ctx, Some("i32"));
                let wc = Self::coerce_scalar(out, ctx, &wv, &wt, "i32");
                let (hv, ht) = Self::lower_expr(out, &args[3], ctx, Some("i32"));
                let hc = Self::coerce_scalar(out, ctx, &hv, &ht, "i32");
                let sv = lower_slice_arg(out, ctx, &args[4]);
                out.push_str(&format!(
                    "  call void @__rts_window_draw_blit_rgba(ptr {}, i32 {}, i32 {}, i32 {}, i32 {}, %rts_slice_t {})\n",
                    cap_ptr, xc, yc, wc, hc, sv
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::WindowHost, "close") => {
                out.push_str(&format!("  call void @__rts_window_close(ptr {})\n", cap_ptr));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::WindowHost, "is_smoke_test") => {
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_window_is_smoke_test(ptr {})\n",
                    r, cap_ptr
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::WindowHost, "native_handle") => {
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i64 @__rts_window_native_handle(ptr {})\n",
                    r, cap_ptr
                ));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::InputDevice, "poll") => {
                out.push_str(&format!("  call void @__rts_input_poll(ptr {})\n", cap_ptr));
                Some(("0".to_string(), "i32".to_string()))
            }
            (
                CapabilityKind::InputDevice,
                "is_key_down" | "was_key_pressed" | "was_gamepad_pressed",
            ) if args.len() == 1 => {
                let (kv, kt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let kc = Self::coerce_scalar(out, ctx, &kv, &kt, "i32");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_input_{}(ptr {}, i32 {})\n",
                    r, method, cap_ptr, kc
                ));
                Some((r, "i1".to_string()))
            }
            (
                CapabilityKind::InputDevice,
                "mouse_x"
                | "mouse_y"
                | "mouse_dx"
                | "mouse_dy"
                | "raw_mouse_dx"
                | "raw_mouse_dy"
                | "mouse_wheel_delta",
            ) => {
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_input_{}(ptr {})\n",
                    r, method, cap_ptr
                ));
                Some((r, "i32".to_string()))
            }
            (
                CapabilityKind::InputDevice,
                "mouse_left_down"
                | "mouse_clicked"
                | "mouse_right_down"
                | "mouse_right_clicked"
                | "gamepad_connected"
                | "gamepad_aim_active"
                | "gamepad_fire_down",
            ) => {
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_input_{}(ptr {})\n",
                    r, method, cap_ptr
                ));
                Some((r, "i1".to_string()))
            }
            (
                CapabilityKind::InputDevice,
                "gamepad_move_x"
                | "gamepad_move_y"
                | "gamepad_aim_x"
                | "gamepad_aim_y"
                | "gamepad_left_trigger"
                | "gamepad_right_trigger",
            ) => {
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call float @__rts_input_{}(ptr {})\n",
                    r, method, cap_ptr
                ));
                Some((r, "float".to_string()))
            }
            (CapabilityKind::InputDevice, "set_vibration") if args.len() == 1 => {
                let (iv, it) = Self::lower_expr(out, &args[0], ctx, Some("float"));
                let ic = Self::coerce_scalar(out, ctx, &iv, &it, "float");
                out.push_str(&format!(
                    "  call void @__rts_input_set_vibration(ptr {}, float {})\n",
                    cap_ptr, ic
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::FileSystem, "create_dir" | "exists") if args.len() == 1 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_fs_{}(ptr {}, ptr {})\n",
                    r, method, cap_ptr, pc
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::FileSystem, "file_size") if args.len() == 1 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i64 @__rts_fs_file_size(ptr {}, ptr {})\n",
                    r, cap_ptr, pc
                ));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::FileSystem, "write_text") if args.len() == 2 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                let (tv, tt) = Self::lower_expr(out, &args[1], ctx, Some("ptr"));
                let tc = Self::coerce_scalar(out, ctx, &tv, &tt, "ptr");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_fs_write_text(ptr {}, ptr {}, ptr {})\n",
                    r, cap_ptr, pc, tc
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::FileSystem, "read_text" | "read_raw_slice" | "list_dir")
                if args.len() == 2 =>
            {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                let sv = lower_slice_arg(out, ctx, &args[1]);
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i64 @__rts_fs_{}(ptr {}, ptr {}, %rts_slice_t {})\n",
                    r, method, cap_ptr, pc, sv
                ));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::FileSystem, "write_raw_slice") if args.len() == 2 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                let sv = lower_slice_arg(out, ctx, &args[1]);
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_fs_write_raw_slice(ptr {}, ptr {}, %rts_slice_t {})\n",
                    r, cap_ptr, pc, sv
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::FileSystem, "write_raw_len") if args.len() == 3 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                let sv = lower_slice_arg(out, ctx, &args[1]);
                let (lv, lt) = Self::lower_expr(out, &args[2], ctx, Some("i64"));
                let lc = Self::coerce_scalar(out, ctx, &lv, &lt, "i64");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_fs_write_raw_len(ptr {}, ptr {}, %rts_slice_t {}, i64 {})\n",
                    r, cap_ptr, pc, sv, lc
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::FileSystem, "load_image_rgba") if args.len() == 3 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                let dv = lower_slice_arg(out, ctx, &args[1]);
                let dimv = lower_slice_arg(out, ctx, &args[2]);
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_fs_load_image_rgba(ptr {}, ptr {}, %rts_slice_t {}, %rts_slice_t {})\n",
                    r, cap_ptr, pc, dv, dimv
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::FileSystem, "write_raw") if args.len() == 3 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                let (dv, dt) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let dc = Self::coerce_scalar(out, ctx, &dv, &dt, "i64");
                let (sv, st) = Self::lower_expr(out, &args[2], ctx, Some("i64"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i64");
                let dptr = ctx.next_reg();
                out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", dptr, dc));
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_fs_write_bytes(ptr {}, ptr {}, ptr {}, i64 {})\n",
                    r, cap_ptr, pc, dptr, sc
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::FileSystem, "read_raw") if args.len() == 3 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                let (dv, dt) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let dc = Self::coerce_scalar(out, ctx, &dv, &dt, "i64");
                let (sv, st) = Self::lower_expr(out, &args[2], ctx, Some("i64"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i64");
                let dptr = ctx.next_reg();
                out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", dptr, dc));
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i64 @__rts_fs_read_raw(ptr {}, ptr {}, ptr {}, i64 {})\n",
                    r, cap_ptr, pc, dptr, sc
                ));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::FileSystem, "write_struct" | "read_struct") if args.len() == 2 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                if let Some((data_ptr, data_ty)) = Self::lower_lvalue_ptr(out, &args[1], ctx) {
                    let sz_ptr = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = getelementptr {}, ptr null, i32 1\n",
                        sz_ptr, data_ty
                    ));
                    let sz_val = ctx.next_reg();
                    out.push_str(&format!("  {} = ptrtoint ptr {} to i64\n", sz_val, sz_ptr));
                    let helper = if method == "write_struct" {
                        "@__rts_fs_write_bytes"
                    } else {
                        "@__rts_fs_read_bytes"
                    };
                    let r = ctx.next_reg();
                    out.push_str(&format!(
                        "  {} = call i1 {}(ptr {}, ptr {}, ptr {}, i64 {})\n",
                        r, helper, cap_ptr, pc, data_ptr, sz_val
                    ));
                    Some((r, "i1".to_string()))
                } else {
                    Some(("0".to_string(), "i1".to_string()))
                }
            }
            (CapabilityKind::AudioDevice, "write_synth_wav") if args.len() == 4 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                let (srv, srt) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                let src = Self::coerce_scalar(out, ctx, &srv, &srt, "i32");
                let (nv, nt) = Self::lower_expr(out, &args[2], ctx, Some("i32"));
                let nc = Self::coerce_scalar(out, ctx, &nv, &nt, "i32");
                let (mv, mt) = Self::lower_expr(out, &args[3], ctx, Some("i32"));
                let mc = Self::coerce_scalar(out, ctx, &mv, &mt, "i32");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_audio_write_synth_wav(ptr {}, ptr {}, i32 {}, i32 {}, i32 {})\n",
                    r, cap_ptr, pc, src, nc, mc
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::AudioDevice, "play_wav_async") if args.len() == 1 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                out.push_str(&format!(
                    "  call void @__rts_audio_play_wav_async(ptr {}, ptr {})\n",
                    cap_ptr, pc
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::AudioDevice, "mixer_init") if args.len() == 1 => {
                let (srv, srt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let src = Self::coerce_scalar(out, ctx, &srv, &srt, "i32");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_audio_mixer_init(ptr {}, i32 {})\n",
                    r, cap_ptr, src
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::AudioDevice, "mixer_load_wav") if args.len() == 2 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let (pv, pt) = Self::lower_expr(out, &args[1], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_audio_mixer_load_wav(ptr {}, i32 {}, ptr {})\n",
                    r, cap_ptr, sc, pc
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::AudioDevice, "mixer_play") if args.len() == 5 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let (gv, gt) = Self::lower_expr(out, &args[1], ctx, Some("float"));
                let gc = Self::coerce_scalar(out, ctx, &gv, &gt, "float");
                let (pv, pt) = Self::lower_expr(out, &args[2], ctx, Some("float"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "float");
                let (lv, lt) = Self::lower_expr(out, &args[3], ctx, Some("float"));
                let lc = Self::coerce_scalar(out, ctx, &lv, &lt, "float");
                let (bv, bt) = Self::lower_expr(out, &args[4], ctx, Some("i1"));
                let bc = Self::ensure_i1(out, ctx, &bv, &bt);
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_audio_mixer_play(ptr {}, i32 {}, float {}, float {}, float {}, i1 {})\n",
                    r, cap_ptr, sc, gc, pc, lc, bc
                ));
                Some((r, "i32".to_string()))
            }
            (CapabilityKind::AudioDevice, "mixer_set_channel") if args.len() == 4 => {
                let (cv, ct) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let cc = Self::coerce_scalar(out, ctx, &cv, &ct, "i32");
                let (gv, gt) = Self::lower_expr(out, &args[1], ctx, Some("float"));
                let gc = Self::coerce_scalar(out, ctx, &gv, &gt, "float");
                let (pv, pt) = Self::lower_expr(out, &args[2], ctx, Some("float"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "float");
                let (lv, lt) = Self::lower_expr(out, &args[3], ctx, Some("float"));
                let lc = Self::coerce_scalar(out, ctx, &lv, &lt, "float");
                out.push_str(&format!(
                    "  call void @__rts_audio_mixer_set_channel(ptr {}, i32 {}, float {}, float {}, float {})\n",
                    cap_ptr, cc, gc, pc, lc
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::AudioDevice, "mixer_stop_channel") if args.len() == 1 => {
                let (cv, ct) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let cc = Self::coerce_scalar(out, ctx, &cv, &ct, "i32");
                out.push_str(&format!(
                    "  call void @__rts_audio_mixer_stop_channel(ptr {}, i32 {})\n",
                    cap_ptr, cc
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::AudioDevice, "mixer_mix_frame") if args.len() == 1 => {
                let sv = lower_slice_arg(out, ctx, &args[0]);
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i64 @__rts_audio_mixer_mix_frame(ptr {}, %rts_slice_t {})\n",
                    r, cap_ptr, sv
                ));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::AudioDevice, "mixer_submit_pcm") if args.len() == 2 => {
                let sv = lower_slice_arg(out, ctx, &args[0]);
                let (fv, ft) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let fc = Self::coerce_scalar(out, ctx, &fv, &ft, "i64");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_audio_mixer_submit_pcm(ptr {}, %rts_slice_t {}, i64 {})\n",
                    r, cap_ptr, sv, fc
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::AudioDevice, "mixer_stream_open") if args.len() == 2 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "ptr");
                let (lv, lt) = Self::lower_expr(out, &args[1], ctx, Some("i1"));
                let lc = Self::ensure_i1(out, ctx, &lv, &lt);
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_audio_mixer_stream_open(ptr {}, ptr {}, i1 {})\n",
                    r, cap_ptr, pc, lc
                ));
                Some((r, "i32".to_string()))
            }
            (CapabilityKind::AudioDevice, "mixer_stream_update") if args.len() == 2 => {
                let (iv, it) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let ic = Self::coerce_scalar(out, ctx, &iv, &it, "i32");
                let sv = lower_slice_arg(out, ctx, &args[1]);
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i64 @__rts_audio_mixer_stream_update(ptr {}, i32 {}, %rts_slice_t {})\n",
                    r, cap_ptr, ic, sv
                ));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::AudioDevice, "mixer_stream_close") if args.len() == 1 => {
                let (iv, it) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let ic = Self::coerce_scalar(out, ctx, &iv, &it, "i32");
                out.push_str(&format!(
                    "  call void @__rts_audio_mixer_stream_close(ptr {}, i32 {})\n",
                    cap_ptr, ic
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::AudioInput, "open") if args.len() == 1 => {
                let (srv, srt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let src = Self::coerce_scalar(out, ctx, &srv, &srt, "i32");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_audio_input_open(ptr {}, i32 {})\n",
                    r, cap_ptr, src
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::AudioInput, "set_muted") if args.len() == 1 => {
                let (bv, bt) = Self::lower_expr(out, &args[0], ctx, Some("i1"));
                let bc = Self::ensure_i1(out, ctx, &bv, &bt);
                out.push_str(&format!(
                    "  call void @__rts_audio_input_set_muted(ptr {}, i1 {})\n",
                    cap_ptr, bc
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::AudioInput, "is_muted") => {
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i1 @__rts_audio_input_is_muted(ptr {})\n",
                    r, cap_ptr
                ));
                Some((r, "i1".to_string()))
            }
            (CapabilityKind::AudioInput, "read_pcm") if args.len() == 1 => {
                let sv = lower_slice_arg(out, ctx, &args[0]);
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i64 @__rts_audio_input_read_pcm(ptr {}, %rts_slice_t {})\n",
                    r, cap_ptr, sv
                ));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::AudioInput, "close") => {
                out.push_str(&format!("  call void @__rts_audio_input_close(ptr {})\n", cap_ptr));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::Network, "udp_bind" | "tcp_listen") if args.len() == 1 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("i16"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "i16");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_net_{}(ptr {}, i16 {})\n",
                    r, method, cap_ptr, pc
                ));
                Some((r, "i32".to_string()))
            }
            (CapabilityKind::Network, "udp_send_to") if args.len() == 4 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let (iv, it) = Self::lower_expr(out, &args[1], ctx, Some("ptr"));
                let ic = Self::coerce_scalar(out, ctx, &iv, &it, "ptr");
                let (pv, pt) = Self::lower_expr(out, &args[2], ctx, Some("i16"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "i16");
                let dv = lower_slice_arg(out, ctx, &args[3]);
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_net_udp_send_to(ptr {}, i32 {}, ptr {}, i16 {}, %rts_slice_t {})\n",
                    r, cap_ptr, sc, ic, pc, dv
                ));
                Some((r, "i32".to_string()))
            }
            (CapabilityKind::Network, "udp_send_to_len") if args.len() == 5 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let (iv, it) = Self::lower_expr(out, &args[1], ctx, Some("ptr"));
                let ic = Self::coerce_scalar(out, ctx, &iv, &it, "ptr");
                let (pv, pt) = Self::lower_expr(out, &args[2], ctx, Some("i16"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "i16");
                let dv = lower_slice_arg(out, ctx, &args[3]);
                let (lv, lt) = Self::lower_expr(out, &args[4], ctx, Some("i64"));
                let lc = Self::coerce_scalar(out, ctx, &lv, &lt, "i64");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_net_udp_send_to_len(ptr {}, i32 {}, ptr {}, i16 {}, %rts_slice_t {}, i64 {})\n",
                    r, cap_ptr, sc, ic, pc, dv, lc
                ));
                Some((r, "i32".to_string()))
            }
            (CapabilityKind::Network, "udp_recv_from") if args.len() == 3 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let ov = lower_slice_arg(out, ctx, &args[1]);
                let sip = lower_slice_arg(out, ctx, &args[2]);
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_net_udp_recv_from(ptr {}, i32 {}, %rts_slice_t {}, %rts_slice_t {})\n",
                    r, cap_ptr, sc, ov, sip
                ));
                Some((r, "i32".to_string()))
            }
            (CapabilityKind::Network, "udp_recv_from_peer") if args.len() == 4 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let ov = lower_slice_arg(out, ctx, &args[1]);
                let sip = lower_slice_arg(out, ctx, &args[2]);
                let spp = lower_slice_arg(out, ctx, &args[3]);
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_net_udp_recv_from_peer(ptr {}, i32 {}, %rts_slice_t {}, %rts_slice_t {}, %rts_slice_t {})\n",
                    r, cap_ptr, sc, ov, sip, spp
                ));
                Some((r, "i32".to_string()))
            }
            (CapabilityKind::Network, "local_port" | "udp_last_peer_port") if args.len() == 1 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i16 @__rts_net_{}(ptr {}, i32 {})\n",
                    r, method, cap_ptr, sc
                ));
                Some((r, "i16".to_string()))
            }
            (CapabilityKind::Network, "tcp_connect") if args.len() == 2 => {
                let (iv, it) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let ic = Self::coerce_scalar(out, ctx, &iv, &it, "ptr");
                let (pv, pt) = Self::lower_expr(out, &args[1], ctx, Some("i16"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "i16");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_net_tcp_connect(ptr {}, ptr {}, i16 {})\n",
                    r, cap_ptr, ic, pc
                ));
                Some((r, "i32".to_string()))
            }
            (CapabilityKind::Network, "tcp_accept") if args.len() == 1 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_net_tcp_accept(ptr {}, i32 {})\n",
                    r, cap_ptr, sc
                ));
                Some((r, "i32".to_string()))
            }
            (CapabilityKind::Network, "tcp_send" | "tcp_recv") if args.len() == 2 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let dv = lower_slice_arg(out, ctx, &args[1]);
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_net_{}(ptr {}, i32 {}, %rts_slice_t {})\n",
                    r, method, cap_ptr, sc, dv
                ));
                Some((r, "i32".to_string()))
            }
            (CapabilityKind::Network, "tcp_send_len") if args.len() == 3 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let dv = lower_slice_arg(out, ctx, &args[1]);
                let (lv, lt) = Self::lower_expr(out, &args[2], ctx, Some("i64"));
                let lc = Self::coerce_scalar(out, ctx, &lv, &lt, "i64");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i32 @__rts_net_tcp_send_len(ptr {}, i32 {}, %rts_slice_t {}, i64 {})\n",
                    r, cap_ptr, sc, dv, lc
                ));
                Some((r, "i32".to_string()))
            }
            (CapabilityKind::Network, "close_socket") if args.len() == 1 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                out.push_str(&format!(
                    "  call void @__rts_net_close_socket(ptr {}, i32 {})\n",
                    cap_ptr, sc
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::Clock, "tick_frame_fps") if args.len() == 1 => {
                let (fv, ft) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let fc = Self::coerce_scalar(out, ctx, &fv, &ft, "i32");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call float @__rts_clock_tick_frame_fps(ptr {}, i32 {})\n",
                    r, cap_ptr, fc
                ));
                Some((r, "float".to_string()))
            }
            (CapabilityKind::Clock, "last_frame_ms") => {
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call float @__rts_clock_last_frame_ms(ptr {})\n",
                    r, cap_ptr
                ));
                Some((r, "float".to_string()))
            }
            (CapabilityKind::PortIO, "out_u8") if args.len() == 2 => {
                let (ov, ot) = Self::lower_expr(out, &args[0], ctx, Some("i16"));
                let oc = Self::coerce_scalar(out, ctx, &ov, &ot, "i16");
                let port = ctx.next_reg();
                out.push_str(&format!("  {} = add i16 {}, {}\n", port, base_addr as u16, oc));
                let (vv, vt) = Self::lower_expr(out, &args[1], ctx, Some("i8"));
                let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i8");
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    let p64 = ctx.next_reg();
                    out.push_str(&format!("  {} = zext i16 {} to i64\n", p64, port));
                    let ap = ctx.next_reg();
                    out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", ap, p64));
                    out.push_str(&format!("  store volatile i8 {}, ptr {}, align 1\n", vc, ap));
                } else {
                    out.push_str(&format!(
                        "  call void asm sideeffect \"outb $0, $1\", \"{{al}},{{dx}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i8 {}, i16 {})\n",
                        vc, port
                    ));
                }
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::PortIO, "in_u8") if args.len() == 1 => {
                let (ov, ot) = Self::lower_expr(out, &args[0], ctx, Some("i16"));
                let oc = Self::coerce_scalar(out, ctx, &ov, &ot, "i16");
                let port = ctx.next_reg();
                out.push_str(&format!("  {} = add i16 {}, {}\n", port, base_addr as u16, oc));
                let r = ctx.next_reg();
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    let p64 = ctx.next_reg();
                    out.push_str(&format!("  {} = zext i16 {} to i64\n", p64, port));
                    let ap = ctx.next_reg();
                    out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", ap, p64));
                    out.push_str(&format!("  {} = load volatile i8, ptr {}, align 1\n", r, ap));
                } else {
                    out.push_str(&format!(
                        "  {} = call i8 asm sideeffect \"inb $1, $0\", \"={{al}},{{dx}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i16 {})\n",
                        r, port
                    ));
                }
                Some((r, "i8".to_string()))
            }
            (CapabilityKind::PortIO, "out_u16") if args.len() == 2 => {
                let (ov, ot) = Self::lower_expr(out, &args[0], ctx, Some("i16"));
                let oc = Self::coerce_scalar(out, ctx, &ov, &ot, "i16");
                let port = ctx.next_reg();
                out.push_str(&format!("  {} = add i16 {}, {}\n", port, base_addr as u16, oc));
                let (vv, vt) = Self::lower_expr(out, &args[1], ctx, Some("i16"));
                let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i16");
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    let p64 = ctx.next_reg();
                    out.push_str(&format!("  {} = zext i16 {} to i64\n", p64, port));
                    let ap = ctx.next_reg();
                    out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", ap, p64));
                    out.push_str(&format!("  store volatile i16 {}, ptr {}, align 2\n", vc, ap));
                } else {
                    out.push_str(&format!(
                        "  call void asm sideeffect \"outw $0, $1\", \"{{ax}},{{dx}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i16 {}, i16 {})\n",
                        vc, port
                    ));
                }
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::PortIO, "in_u16") if args.len() == 1 => {
                let (ov, ot) = Self::lower_expr(out, &args[0], ctx, Some("i16"));
                let oc = Self::coerce_scalar(out, ctx, &ov, &ot, "i16");
                let port = ctx.next_reg();
                out.push_str(&format!("  {} = add i16 {}, {}\n", port, base_addr as u16, oc));
                let r = ctx.next_reg();
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    let p64 = ctx.next_reg();
                    out.push_str(&format!("  {} = zext i16 {} to i64\n", p64, port));
                    let ap = ctx.next_reg();
                    out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", ap, p64));
                    out.push_str(&format!("  {} = load volatile i16, ptr {}, align 2\n", r, ap));
                } else {
                    out.push_str(&format!(
                        "  {} = call i16 asm sideeffect \"inw $1, $0\", \"={{ax}},{{dx}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i16 {})\n",
                        r, port
                    ));
                }
                Some((r, "i16".to_string()))
            }
            (CapabilityKind::PortIO, "out_u32") if args.len() == 2 => {
                let (ov, ot) = Self::lower_expr(out, &args[0], ctx, Some("i16"));
                let oc = Self::coerce_scalar(out, ctx, &ov, &ot, "i16");
                let port = ctx.next_reg();
                out.push_str(&format!("  {} = add i16 {}, {}\n", port, base_addr as u16, oc));
                let (vv, vt) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i32");
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    let p64 = ctx.next_reg();
                    out.push_str(&format!("  {} = zext i16 {} to i64\n", p64, port));
                    let ap = ctx.next_reg();
                    out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", ap, p64));
                    out.push_str(&format!("  store volatile i32 {}, ptr {}, align 4\n", vc, ap));
                } else {
                    out.push_str(&format!(
                        "  call void asm sideeffect \"outl $0, $1\", \"{{eax}},{{dx}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i32 {}, i16 {})\n",
                        vc, port
                    ));
                }
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::PortIO, "in_u32") if args.len() == 1 => {
                let (ov, ot) = Self::lower_expr(out, &args[0], ctx, Some("i16"));
                let oc = Self::coerce_scalar(out, ctx, &ov, &ot, "i16");
                let port = ctx.next_reg();
                out.push_str(&format!("  {} = add i16 {}, {}\n", port, base_addr as u16, oc));
                let r = ctx.next_reg();
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    let p64 = ctx.next_reg();
                    out.push_str(&format!("  {} = zext i16 {} to i64\n", p64, port));
                    let ap = ctx.next_reg();
                    out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", ap, p64));
                    out.push_str(&format!("  {} = load volatile i32, ptr {}, align 4\n", r, ap));
                } else {
                    out.push_str(&format!(
                        "  {} = call i32 asm sideeffect \"inl $1, $0\", \"={{eax}},{{dx}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i16 {})\n",
                        r, port
                    ));
                }
                Some((r, "i32".to_string()))
            }
            (
                CapabilityKind::MmioRegion,
                "read_u8_volatile" | "read_u32_volatile" | "read_u64_volatile",
            ) if args.len() == 1 => {
                let (ov, ot) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let oc = Self::coerce_scalar(out, ctx, &ov, &ot, "i64");
                let addr = ctx.next_reg();
                out.push_str(&format!("  {} = add i64 {}, {}\n", addr, base_addr, oc));
                let ptr_r = ctx.next_reg();
                out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", ptr_r, addr));
                let (ty, align) = match method {
                    "read_u8_volatile" => ("i8", 1),
                    "read_u64_volatile" => ("i64", 8),
                    _ => ("i32", 4),
                };
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = load volatile {}, ptr {}, align {}\n",
                    r, ty, ptr_r, align
                ));
                Some((r, ty.to_string()))
            }
            (
                CapabilityKind::MmioRegion,
                "write_u8_volatile" | "write_u32_volatile" | "write_u64_volatile",
            ) if args.len() == 2 => {
                let (ov, ot) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let oc = Self::coerce_scalar(out, ctx, &ov, &ot, "i64");
                let addr = ctx.next_reg();
                out.push_str(&format!("  {} = add i64 {}, {}\n", addr, base_addr, oc));
                let ptr_r = ctx.next_reg();
                out.push_str(&format!("  {} = inttoptr i64 {} to ptr\n", ptr_r, addr));
                let (ty, align) = match method {
                    "write_u8_volatile" => ("i8", 1),
                    "write_u64_volatile" => ("i64", 8),
                    _ => ("i32", 4),
                };
                let (vv, vt) = Self::lower_expr(out, &args[1], ctx, Some(ty));
                let vc = Self::coerce_scalar(out, ctx, &vv, &vt, ty);
                out.push_str(&format!(
                    "  store volatile {} {}, ptr {}, align {}\n",
                    ty, vc, ptr_r, align
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::CpuControl, "cli") => {
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    out.push_str("  call void asm sideeffect \"msr daifset, #15\", \"~{memory}\"()\n");
                } else {
                    out.push_str("  call void asm sideeffect \"cli\", \"~{memory},~{dirflag},~{fpsr},~{flags}\"()\n");
                }
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::CpuControl, "sti") => {
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    out.push_str("  call void asm sideeffect \"msr daifclr, #15\", \"~{memory}\"()\n");
                } else {
                    out.push_str("  call void asm sideeffect \"sti\", \"~{memory},~{dirflag},~{fpsr},~{flags}\"()\n");
                }
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::CpuControl, "hlt") => {
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    out.push_str("  call void asm sideeffect \"wfi\", \"~{memory}\"()\n");
                } else {
                    out.push_str("  call void asm sideeffect \"hlt\", \"~{memory},~{dirflag},~{fpsr},~{flags}\"()\n");
                }
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::CpuControl, "breakpoint") => {
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    out.push_str("  call void asm sideeffect \"brk #0\", \"~{memory}\"()\n");
                } else {
                    out.push_str("  call void asm sideeffect \"int3\", \"~{memory}\"()\n");
                }
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::CpuControl, "barrier") => {
                out.push_str("  call void asm sideeffect \"\", \"~{memory}\"()\n");
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::CpuControl, "prepare_task_stack") if args.len() == 3 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let (tv, tt) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let tc = Self::coerce_scalar(out, ctx, &tv, &tt, "i64");
                let entry_sym = if let Expr::Ident(fname, _) = &args[2] {
                    ctx.task_entry_syms
                        .get(fname)
                        .cloned()
                        .unwrap_or_else(|| format!("@__rts_task_entry_{}_{}", ctx.mod_prefix, fname))
                } else {
                    "null".to_string()
                };
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i64 @__rts_prepare_task_stack(i32 {}, i64 {}, ptr {})\n",
                    r, sc, tc, entry_sym
                ));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::CpuControl, "switch_task") if args.len() == 2 => {
                let (fv, ft) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let fc = Self::coerce_scalar(out, ctx, &fv, &ft, "i32");
                let (tv, tt) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                let tc = Self::coerce_scalar(out, ctx, &tv, &tt, "i32");
                out.push_str(&format!(
                    "  call void @__rts_cpu_switch_task(i32 {}, i32 {})\n",
                    fc, tc
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::CpuControl, "init_syscall") if args.len() == 1 => {
                let entry_sym = if let Expr::Ident(fname, _) = &args[0] {
                    ctx.syscall_entry_syms
                        .get(fname)
                        .cloned()
                        .unwrap_or_else(|| format!("@__rts_syscall_tramp_{}_{}", ctx.mod_prefix, fname))
                } else {
                    "null".to_string()
                };
                out.push_str(&format!("  call void @__rts_init_syscall(ptr {})\n", entry_sym));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::CpuControl, "enter_user_mode") if args.len() == 2 => {
                let (rv, rt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let rc = Self::coerce_scalar(out, ctx, &rv, &rt, "i64");
                let (sv, st) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i64");
                let res = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i64 @__rts_enter_ring3(i64 {}, i64 {})\n",
                    res, rc, sc
                ));
                Some((res, "i64".to_string()))
            }
            (CapabilityKind::CpuControl, "finish_user_mode") => {
                out.push_str("  call void @__rts_finish_user_mode()\n");
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::CpuControl, "set_kernel_stack") if args.len() == 1 => {
                let (tv, tt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let tc = Self::coerce_scalar(out, ctx, &tv, &tt, "i64");
                out.push_str(&format!("  call void @__rts_set_kernel_stack(i64 {})\n", tc));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::CpuControl, "proc_kstack_top") if args.len() == 1 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i64 @__rts_proc_kstack_top(i32 {})\n",
                    r, sc
                ));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::CpuControl, "prepare_user_frame") if args.len() == 3 => {
                let (sv, st) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "i32");
                let (rv, rt) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let rc = Self::coerce_scalar(out, ctx, &rv, &rt, "i64");
                let (uv, ut) = Self::lower_expr(out, &args[2], ctx, Some("i64"));
                let uc = Self::coerce_scalar(out, ctx, &uv, &ut, "i64");
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = call i64 @__rts_prepare_user_frame(i32 {}, i64 {}, i64 {})\n",
                    r, sc, rc, uc
                ));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::CpuControl, "run_user_frame") if args.len() == 1 => {
                let (fv, ft) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let fc = Self::coerce_scalar(out, ctx, &fv, &ft, "i64");
                let r = ctx.next_reg();
                out.push_str(&format!("  {} = call i64 @__rts_run_user_frame(i64 {})\n", r, fc));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::CpuControl, "resume_user_frame") if args.len() == 1 => {
                let (fv, ft) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let fc = Self::coerce_scalar(out, ctx, &fv, &ft, "i64");
                out.push_str(&format!("  call void @__rts_resume_user_frame(i64 {})\n", fc));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::CpuControl, "syscall_frame_rsp") => {
                let r = ctx.next_reg();
                out.push_str(&format!("  {} = call i64 @__rts_syscall_frame_rsp()\n", r));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::CpuControl, "read_cr2") => {
                let r = ctx.next_reg();
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    out.push_str(&format!(
                        "  {} = call i64 asm sideeffect \"mrs $0, far_el1\", \"=r\"()\n",
                        r
                    ));
                } else {
                    out.push_str(&format!(
                        "  {} = call i64 asm sideeffect \"mov %cr2, $0\", \"=r,~{{dirflag}},~{{fpsr}},~{{flags}}\"()\n",
                        r
                    ));
                }
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::CpuControl, "read_cr3") => {
                let r = ctx.next_reg();
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    out.push_str(&format!(
                        "  {} = call i64 asm sideeffect \"mrs $0, ttbr0_el1\", \"=r\"()\n",
                        r
                    ));
                } else {
                    out.push_str(&format!(
                        "  {} = call i64 asm sideeffect \"mov %cr3, $0\", \"=r,~{{dirflag}},~{{fpsr}},~{{flags}}\"()\n",
                        r
                    ));
                }
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::CpuControl, "rdtsc") => {
                let r = ctx.next_reg();
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    out.push_str(&format!(
                        "  {} = call i64 asm sideeffect \"mrs $0, cntvct_el0\", \"=r\"()\n",
                        r
                    ));
                } else {
                    out.push_str(&format!(
                        "  {} = call i64 asm sideeffect \"rdtsc\\0Ashl $$32, %rdx\\0Aor %rdx, $0\", \"={{rax}},~{{rdx}},~{{dirflag}},~{{fpsr}},~{{flags}}\"()\n",
                        r
                    ));
                }
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::CpuControl, "read_msr") if args.len() == 1 => {
                let (mv, mt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let mc = Self::coerce_scalar(out, ctx, &mv, &mt, "i32");
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    Some(("0".to_string(), "i64".to_string()))
                } else {
                    let res = ctx.next_reg();
                    let lo32 = ctx.next_reg();
                    let hi32 = ctx.next_reg();
                    let lo64 = ctx.next_reg();
                    let hi64 = ctx.next_reg();
                    let hi_sh = ctx.next_reg();
                    let val = ctx.next_reg();
                    out.push_str(&format!(
                        "  {res} = call {{ i32, i32 }} asm sideeffect \"rdmsr\", \"={{ax}},={{dx}},{{cx}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i32 {mc})\n\
  {lo32} = extractvalue {{ i32, i32 }} {res}, 0\n\
  {hi32} = extractvalue {{ i32, i32 }} {res}, 1\n\
  {lo64} = zext i32 {lo32} to i64\n\
  {hi64} = zext i32 {hi32} to i64\n\
  {hi_sh} = shl i64 {hi64}, 32\n\
  {val} = or i64 {lo64}, {hi_sh}\n"
                    ));
                    Some((val, "i64".to_string()))
                }
            }
            (CapabilityKind::CpuControl, "write_msr") if args.len() == 2 => {
                let (mv, mt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let mc = Self::coerce_scalar(out, ctx, &mv, &mt, "i32");
                let (vv, vt) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i64");
                if ctx.baremetal_arch != Some(BaremetalArch::Aarch64) {
                    let lo32 = ctx.next_reg();
                    let hi64 = ctx.next_reg();
                    let hi32 = ctx.next_reg();
                    out.push_str(&format!(
                        "  {lo32} = trunc i64 {vc} to i32\n\
  {hi64} = lshr i64 {vc}, 32\n\
  {hi32} = trunc i64 {hi64} to i32\n\
  call void asm sideeffect \"wrmsr\", \"{{cx}},{{ax}},{{dx}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i32 {mc}, i32 {lo32}, i32 {hi32})\n"
                    ));
                }
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::CpuControl, "atomic_cmpxchg_u64") if args.len() == 3 => {
                let (av, at) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let ac = Self::coerce_scalar(out, ctx, &av, &at, "i64");
                let (ev, et) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let ec = Self::coerce_scalar(out, ctx, &ev, &et, "i64");
                let (dv, dt) = Self::lower_expr(out, &args[2], ctx, Some("i64"));
                let dc = Self::coerce_scalar(out, ctx, &dv, &dt, "i64");
                let p = ctx.next_reg();
                let res = ctx.next_reg();
                let ok1 = ctx.next_reg();
                let ok64 = ctx.next_reg();
                out.push_str(&format!(
                    "  {p} = inttoptr i64 {ac} to ptr\n\
  {res} = cmpxchg ptr {p}, i64 {ec}, i64 {dc} seq_cst seq_cst\n\
  {ok1} = extractvalue {{ i64, i1 }} {res}, 1\n\
  {ok64} = zext i1 {ok1} to i64\n"
                ));
                Some((ok64, "i64".to_string()))
            }
            (CapabilityKind::CpuControl, "smp_mailbox_addr") => {
                let r = ctx.next_reg();
                out.push_str(&format!("  {r} = ptrtoint ptr @__rts_smp_mailbox to i64\n"));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::CpuControl, "smp_ap_entry_addr") => {
                let r = ctx.next_reg();
                out.push_str(&format!("  {r} = ptrtoint ptr @__rts_ap_trampoline to i64\n"));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::CpuControl, "current_cpu_id") => {
                let r = ctx.next_reg();
                out.push_str(&format!("  {r} = call i64 asm sideeffect \"movq %gs:40, $0\", \"=r\"()\n"));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::CpuControl, "smp_ring3_cfg_addr") => {
                let r = ctx.next_reg();
                out.push_str(&format!("  {r} = ptrtoint ptr @__rts_smp_ring3_cfg to i64\n"));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::PageTableRoot, "current_root_phys" | "read_cr3") => {
                let r = ctx.next_reg();
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    out.push_str(&format!(
                        "  {} = call i64 asm sideeffect \"mrs $0, ttbr0_el1\", \"=r\"()\n",
                        r
                    ));
                } else {
                    out.push_str(&format!(
                        "  {} = call i64 asm sideeffect \"mov %cr3, $0\", \"=r,~{{dirflag}},~{{fpsr}},~{{flags}}\"()\n",
                        r
                    ));
                }
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::PageTableRoot, "switch_root_phys") if args.len() == 1 => {
                let (pv, pt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "i64");
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    out.push_str(&format!(
                        "  call void asm sideeffect \"msr ttbr0_el1, $0\\0Aisb\", \"r,~{{memory}}\"(i64 {})\n",
                        pc
                    ));
                } else {
                    out.push_str(&format!(
                        "  call void asm sideeffect \"mov $0, %cr3\", \"r,~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i64 {})\n",
                        pc
                    ));
                }
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::PageTableRoot, "invlpg") if args.len() == 1 => {
                let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i64");
                if ctx.baremetal_arch == Some(BaremetalArch::Aarch64) {
                    out.push_str(&format!(
                        "  call void asm sideeffect \"tlbi vaae1is, $0\\0Adsb ish\\0Aisb\", \"r,~{{memory}}\"(i64 {})\n",
                        vc
                    ));
                } else {
                    out.push_str(&format!(
                        "  call void asm sideeffect \"invlpg ($0)\", \"r,~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i64 {})\n",
                        vc
                    ));
                }
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::PageTableRoot, "read_phys_u64") if args.len() == 2 => {
                let (hv, ht) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let hc = Self::coerce_scalar(out, ctx, &hv, &ht, "i64");
                let (pv, pt) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "i64");
                let va = ctx.next_reg();
                let ptr_r = ctx.next_reg();
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {va} = add i64 {hc}, {pc}\n\
  {ptr_r} = inttoptr i64 {va} to ptr\n\
  {r} = load volatile i64, ptr {ptr_r}, align 8\n"
                ));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::PageTableRoot, "write_phys_u64") if args.len() == 3 => {
                let (hv, ht) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let hc = Self::coerce_scalar(out, ctx, &hv, &ht, "i64");
                let (pv, pt) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "i64");
                let (vv, vt) = Self::lower_expr(out, &args[2], ctx, Some("i64"));
                let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i64");
                let va = ctx.next_reg();
                let ptr_r = ctx.next_reg();
                out.push_str(&format!(
                    "  {va} = add i64 {hc}, {pc}\n\
  {ptr_r} = inttoptr i64 {va} to ptr\n\
  store volatile i64 {vc}, ptr {ptr_r}, align 8\n"
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::PageTableRoot, "zero_phys_page") if args.len() == 2 => {
                let (hv, ht) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let hc = Self::coerce_scalar(out, ctx, &hv, &ht, "i64");
                let (pv, pt) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "i64");
                out.push_str(&format!(
                    "  call void @__rts_zero_phys_page(i64 {hc}, i64 {pc})\n"
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::PageTableRoot, "read_virt_u64") if args.len() == 1 => {
                let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i64");
                let ptr_r = ctx.next_reg();
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {ptr_r} = inttoptr i64 {vc} to ptr\n\
  {r} = load volatile i64, ptr {ptr_r}, align 8\n"
                ));
                Some((r, "i64".to_string()))
            }
            (CapabilityKind::PageTableRoot, "write_virt_u64") if args.len() == 2 => {
                let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i64");
                let (wv, wt) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let wc = Self::coerce_scalar(out, ctx, &wv, &wt, "i64");
                let ptr_r = ctx.next_reg();
                out.push_str(&format!(
                    "  {ptr_r} = inttoptr i64 {vc} to ptr\n\
  store volatile i64 {wc}, ptr {ptr_r}, align 8\n"
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::PageTableRoot, "read_virt_u8") if args.len() == 1 => {
                let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i64");
                let ptr_r = ctx.next_reg();
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {ptr_r} = inttoptr i64 {vc} to ptr\n\
  {r} = load volatile i8, ptr {ptr_r}, align 1\n"
                ));
                Some((r, "i8".to_string()))
            }
            (CapabilityKind::PageTableRoot, "read_phys_u8") if args.len() == 2 => {
                let (hv, ht) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let hc = Self::coerce_scalar(out, ctx, &hv, &ht, "i64");
                let (pv, pt) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "i64");
                let va = ctx.next_reg();
                let ptr_r = ctx.next_reg();
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {va} = add i64 {hc}, {pc}\n\
  {ptr_r} = inttoptr i64 {va} to ptr\n\
  {r} = load volatile i8, ptr {ptr_r}, align 1\n"
                ));
                Some((r, "i8".to_string()))
            }
            (CapabilityKind::PageTableRoot, "write_phys_u8") if args.len() == 3 => {
                let (hv, ht) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let hc = Self::coerce_scalar(out, ctx, &hv, &ht, "i64");
                let (pv, pt) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let pc = Self::coerce_scalar(out, ctx, &pv, &pt, "i64");
                let (vv, vt) = Self::lower_expr(out, &args[2], ctx, Some("i8"));
                let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i8");
                let va = ctx.next_reg();
                let ptr_r = ctx.next_reg();
                out.push_str(&format!(
                    "  {va} = add i64 {hc}, {pc}\n\
  {ptr_r} = inttoptr i64 {va} to ptr\n\
  store volatile i8 {vc}, ptr {ptr_r}, align 1\n"
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::UserSyscall, "write") if args.len() == 1 => {
                let (mv, mt) = Self::lower_expr(out, &args[0], ctx, Some("ptr"));
                let mc = Self::coerce_scalar(out, ctx, &mv, &mt, "ptr");
                let len_r = ctx.next_reg();
                let ptr_i = ctx.next_reg();
                let res = ctx.next_reg();
                out.push_str(&format!(
                    "  {len_r} = call i64 @__rts_str_len(ptr {mc})\n\
  {ptr_i} = ptrtoint ptr {mc} to i64\n\
  {res} = call i64 asm sideeffect \"syscall\", \"={{rax}},{{rax}},{{rdi}},{{rsi}},{{rdx}},~{{rcx}},~{{r11}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i64 1, i64 {ptr_i}, i64 {len_r}, i64 0)\n"
                ));
                Some((res, "i64".to_string()))
            }
            (CapabilityKind::UserSyscall, "write_raw") if args.len() == 2 => {
                let (av, at) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let ac = Self::coerce_scalar(out, ctx, &av, &at, "i64");
                let (lv, lt) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let lc = Self::coerce_scalar(out, ctx, &lv, &lt, "i64");
                let res = ctx.next_reg();
                out.push_str(&format!(
                    "  {res} = call i64 asm sideeffect \"syscall\", \"={{rax}},{{rax}},{{rdi}},{{rsi}},{{rdx}},~{{rcx}},~{{r11}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i64 1, i64 {ac}, i64 {lc}, i64 0)\n"
                ));
                Some((res, "i64".to_string()))
            }
            (CapabilityKind::UserSyscall, "get_ticks") => {
                let res = ctx.next_reg();
                out.push_str(&format!(
                    "  {res} = call i64 asm sideeffect \"syscall\", \"={{rax}},{{rax}},{{rdi}},{{rsi}},{{rdx}},~{{rcx}},~{{r11}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i64 2, i64 0, i64 0, i64 0)\n"
                ));
                Some((res, "i64".to_string()))
            }
            (CapabilityKind::UserSyscall, "get_pid") => {
                let res = ctx.next_reg();
                out.push_str(&format!(
                    "  {res} = call i64 asm sideeffect \"syscall\", \"={{rax}},{{rax}},{{rdi}},{{rsi}},{{rdx}},~{{rcx}},~{{r11}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i64 3, i64 0, i64 0, i64 0)\n"
                ));
                Some((res, "i64".to_string()))
            }
            (CapabilityKind::UserSyscall, "exit") if args.len() == 1 => {
                let (cv, ct) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let cc = Self::coerce_scalar(out, ctx, &cv, &ct, "i64");
                out.push_str(&format!(
                    "  call void asm sideeffect \"syscall\", \"{{rax}},{{rdi}},{{rsi}},{{rdx}},~{{rcx}},~{{r11}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i64 60, i64 {cc}, i64 0, i64 0)\n"
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::UserSyscall, "call") if args.len() == 4 => {
                let (nv, nt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let nc = Self::coerce_scalar(out, ctx, &nv, &nt, "i64");
                let (a0v, a0t) = Self::lower_expr(out, &args[1], ctx, Some("i64"));
                let a0c = Self::coerce_scalar(out, ctx, &a0v, &a0t, "i64");
                let (a1v, a1t) = Self::lower_expr(out, &args[2], ctx, Some("i64"));
                let a1c = Self::coerce_scalar(out, ctx, &a1v, &a1t, "i64");
                let (a2v, a2t) = Self::lower_expr(out, &args[3], ctx, Some("i64"));
                let a2c = Self::coerce_scalar(out, ctx, &a2v, &a2t, "i64");
                let res = ctx.next_reg();
                out.push_str(&format!(
                    "  {res} = call i64 asm sideeffect \"syscall\", \"={{rax}},{{rax}},{{rdi}},{{rsi}},{{rdx}},~{{rcx}},~{{r11}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i64 {nc}, i64 {a0c}, i64 {a1c}, i64 {a2c})\n"
                ));
                Some((res, "i64".to_string()))
            }
            (CapabilityKind::UserSyscall, "call_str") if args.len() == 3 => {
                let (nv, nt) = Self::lower_expr(out, &args[0], ctx, Some("i64"));
                let nc = Self::coerce_scalar(out, ctx, &nv, &nt, "i64");
                let (sv, st) = Self::lower_expr(out, &args[1], ctx, Some("ptr"));
                let sc = Self::coerce_scalar(out, ctx, &sv, &st, "ptr");
                let (a2v, a2t) = Self::lower_expr(out, &args[2], ctx, Some("i64"));
                let a2c = Self::coerce_scalar(out, ctx, &a2v, &a2t, "i64");
                let len_r = ctx.next_reg();
                let ptr_i = ctx.next_reg();
                let res = ctx.next_reg();
                out.push_str(&format!(
                    "  {len_r} = call i64 @__rts_str_len(ptr {sc})\n\
  {ptr_i} = ptrtoint ptr {sc} to i64\n\
  {res} = call i64 asm sideeffect \"syscall\", \"={{rax}},{{rax}},{{rdi}},{{rsi}},{{rdx}},~{{rcx}},~{{r11}},~{{memory}},~{{dirflag}},~{{fpsr}},~{{flags}}\"(i64 {nc}, i64 {ptr_i}, i64 {len_r}, i64 {a2c})\n"
                ));
                Some((res, "i64".to_string()))
            }
            (CapabilityKind::InterruptTable, "register_handler") if args.len() == 2 => {
                let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("i8"));
                let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i8");
                let h_sym = if let Expr::Ident(hname, _) = &args[1] {
                    ctx.interrupt_handler_syms
                        .get(hname)
                        .cloned()
                        .unwrap_or_else(|| format!("@{}_{}", ctx.mod_prefix, hname))
                } else {
                    "null".to_string()
                };
                out.push_str(&format!(
                    "  call void @__rts_idt_register(i8 {}, ptr {})\n",
                    vc, h_sym
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::InterruptTable, "register_preempt_handler") if args.len() == 2 => {
                let (vv, vt) = Self::lower_expr(out, &args[0], ctx, Some("i8"));
                let vc = Self::coerce_scalar(out, ctx, &vv, &vt, "i8");
                let h_sym = if let Expr::Ident(hname, _) = &args[1] {
                    ctx.preempt_handler_syms
                        .get(hname)
                        .cloned()
                        .unwrap_or_else(|| format!("@__rts_preempt_isr_{}_{}", ctx.mod_prefix, hname))
                } else {
                    "null".to_string()
                };
                out.push_str(&format!(
                    "  call void @__rts_idt_register(i8 {}, ptr {})\n",
                    vc, h_sym
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::InterruptTable, "load") => {
                out.push_str("  call void @__rts_idt_load()\n");
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::Framebuffer, "put_pixel") if args.len() == 3 => {
                let (xv, xt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let xc = Self::coerce_scalar(out, ctx, &xv, &xt, "i32");
                let (yv, yt) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                let yc = Self::coerce_scalar(out, ctx, &yv, &yt, "i32");
                let (cv, ct) = Self::lower_expr(out, &args[2], ctx, Some("i32"));
                let cc = Self::coerce_scalar(out, ctx, &cv, &ct, "i32");
                out.push_str(&format!(
                    "  call void @__rts_fb_put_pixel(ptr {}, i32 {}, i32 {}, i32 {})\n",
                    cap_ptr, xc, yc, cc
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            (CapabilityKind::Framebuffer, "fill_rect") if args.len() == 5 => {
                let (xv, xt) = Self::lower_expr(out, &args[0], ctx, Some("i32"));
                let xc = Self::coerce_scalar(out, ctx, &xv, &xt, "i32");
                let (yv, yt) = Self::lower_expr(out, &args[1], ctx, Some("i32"));
                let yc = Self::coerce_scalar(out, ctx, &yv, &yt, "i32");
                let (wv, wt) = Self::lower_expr(out, &args[2], ctx, Some("i32"));
                let wc = Self::coerce_scalar(out, ctx, &wv, &wt, "i32");
                let (hv, ht) = Self::lower_expr(out, &args[3], ctx, Some("i32"));
                let hc = Self::coerce_scalar(out, ctx, &hv, &ht, "i32");
                let (cv, ct) = Self::lower_expr(out, &args[4], ctx, Some("i32"));
                let cc = Self::coerce_scalar(out, ctx, &cv, &ct, "i32");
                out.push_str(&format!(
                    "  call void @__rts_fb_fill_rect(ptr {}, i32 {}, i32 {}, i32 {}, i32 {}, i32 {})\n",
                    cap_ptr, xc, yc, wc, hc, cc
                ));
                Some(("0".to_string(), "i32".to_string()))
            }
            _ => None,
        }
    }

    fn emit_hal_helpers(out: &mut String, static_arena_bytes: usize) {
        out.push_str(&format!(
            r#"; StaticArena O(1) Bump Allocator (configurable via rts.toml, 64-byte aligned)
@__rts_static_arena_buf = internal global [{bytes} x i8] zeroinitializer, align 64
@__rts_static_arena_off = internal global i64 0, align 8
@__rts_static_arena_hdr = internal global %rts_arena_t {{ ptr @__rts_static_arena_buf, i64 {bytes}, i64 0, i64 0 }}, align 8

define internal ptr @__rts_static_arena_alloc(i64 %count, i64 %elem_sz) #0 {{
entry:
  %bytes = mul i64 %count, %elem_sz
  %cur = load i64, ptr @__rts_static_arena_off, align 8
  %add63 = add i64 %cur, 63
  %aligned = and i64 %add63, -64
  %next = add i64 %aligned, %bytes
  %fits = icmp ule i64 %next, {bytes}
  br i1 %fits, label %ok, label %oom
ok:
  store i64 %next, ptr @__rts_static_arena_off, align 8
  %hdr_used = getelementptr inbounds %rts_arena_t, ptr @__rts_static_arena_hdr, i32 0, i32 2
  store i64 %next, ptr %hdr_used, align 8
  %ptr = getelementptr inbounds [{bytes} x i8], ptr @__rts_static_arena_buf, i64 0, i64 %aligned
  call void @llvm.memset.p0.i64(ptr %ptr, i8 0, i64 %bytes, i1 false)
  ret ptr %ptr
oom:
  %fb = call ptr @calloc(i64 %count, i64 %elem_sz)
  ret ptr %fb
}}

define internal i64 @__rts_arena_used_bytes(ptr %a) #0 {{
entry:
  %is_null = icmp eq ptr %a, null
  br i1 %is_null, label %ret0, label %rd
rd:
  %p = getelementptr inbounds %rts_arena_t, ptr %a, i32 0, i32 2
  %v = load i64, ptr %p, align 8
  ret i64 %v
ret0:
  ret i64 0
}}

define internal i64 @__rts_arena_capacity_bytes(ptr %a) #0 {{
entry:
  %is_null = icmp eq ptr %a, null
  br i1 %is_null, label %ret0, label %rd
rd:
  %p = getelementptr inbounds %rts_arena_t, ptr %a, i32 0, i32 1
  %v = load i64, ptr %p, align 8
  ret i64 %v
ret0:
  ret i64 0
}}
"#,
            bytes = static_arena_bytes
        ));
        out.push_str(
            r#"; Self-contained OS/Hardware HAL helpers (`WindowHost`, `InputDevice`, `FileSystem`, `AudioDevice`, `AudioInput`, `NetworkSocket`, `MonotonicClock`)
@.str.hal_wb = private unnamed_addr constant [3 x i8] c"wb\00", align 1
@.str.hal_rb = private unnamed_addr constant [3 x i8] c"rb\00", align 1
@.str.hal_cls = private unnamed_addr constant [21 x i8] c"RustTSHalWindowClass\00", align 1
@.str.hal_font = private unnamed_addr constant [9 x i8] c"Consolas\00", align 1
@.str.hal_star = private unnamed_addr constant [5 x i8] c"%s\*\00", align 1
@.str.hal_xi14 = private unnamed_addr constant [14 x i8] c"xinput1_4.dll\00", align 1
@.str.hal_xi91 = private unnamed_addr constant [16 x i8] c"xinput9_1_0.dll\00", align 1
@.str.hal_xig = private unnamed_addr constant [15 x i8] c"XInputGetState\00", align 1
@.str.hal_xis = private unnamed_addr constant [15 x i8] c"XInputSetState\00", align 1
@.str.hal_riff = private unnamed_addr constant [5 x i8] c"RIFF\00", align 1
@.str.hal_wavefmt = private unnamed_addr constant [9 x i8] c"WAVEfmt \00", align 1
@.str.hal_data = private unnamed_addr constant [5 x i8] c"data\00", align 1
@.str.hal_wave = private unnamed_addr constant [5 x i8] c"WAVE\00", align 1
@.str.hal_fmt4 = private unnamed_addr constant [5 x i8] c"fmt \00", align 1
@.str.hal_smoke_flag = private unnamed_addr constant [13 x i8] c"--smoke-test\00", align 1
@.str.hal_smoke_env = private unnamed_addr constant [15 x i8] c"RTS_SMOKE_TEST\00", align 1
@__rts_smoke_flag_state = internal global i32 0, align 4
@__rts_hal_wheel_accum = internal global i32 0, align 4
@__rts_hal_raw_dx = internal global i32 0, align 4
@__rts_hal_raw_dy = internal global i32 0, align 4
@__rts_hal_cursor_locked = internal global i8 0, align 1
@__rts_hal_locked_hwnd = internal global ptr null, align 8

define internal i1 @__rts_window_is_smoke_test(ptr %w) #0 {
entry:
  %st = load i32, ptr @__rts_smoke_flag_state, align 4
  %uninit = icmp eq i32 %st, 0
  br i1 %uninit, label %detect, label %done
detect:
  %cmd = call ptr @GetCommandLineA()
  %has_cmd = icmp ne ptr %cmd, null
  br i1 %has_cmd, label %chk_cmd, label %chk_env
chk_cmd:
  %found_cmd = call ptr @strstr(ptr %cmd, ptr @.str.hal_smoke_flag)
  %in_cmd = icmp ne ptr %found_cmd, null
  br i1 %in_cmd, label %set_yes, label %chk_env
chk_env:
  %ev = call ptr @getenv(ptr @.str.hal_smoke_env)
  %has_ev = icmp ne ptr %ev, null
  br i1 %has_ev, label %chk_ev_val, label %set_no
chk_ev_val:
  %ch = load i8, ptr %ev, align 1
  %is_one = icmp eq i8 %ch, 49
  br i1 %is_one, label %set_yes, label %set_no
set_yes:
  store i32 1, ptr @__rts_smoke_flag_state, align 4
  ret i1 true
set_no:
  store i32 -1, ptr @__rts_smoke_flag_state, align 4
  ret i1 false
done:
  %res = icmp eq i32 %st, 1
  ret i1 %res
}

define internal i64 @__rts_hal_wndproc(ptr %hwnd, i32 %msg, i64 %wp, i64 %lp) #0 {
entry:
  %raw_sz = alloca i32, align 4
  %raw_buf = alloca [64 x i8], align 8
  %is_close = icmp eq i32 %msg, 16
  %is_destroy = icmp eq i32 %msg, 2
  %quit = or i1 %is_close, %is_destroy
  br i1 %quit, label %post_q, label %chk_wheel
post_q:
  call void @PostQuitMessage(i32 0)
  ret i64 0
chk_wheel:
  %is_wheel = icmp eq i32 %msg, 522
  br i1 %is_wheel, label %do_wheel, label %chk_raw
do_wheel:
  %wp32 = trunc i64 %wp to i32
  %hi = lshr i32 %wp32, 16
  %w16 = trunc i32 %hi to i16
  %w32 = sext i16 %w16 to i32
  %old = load i32, ptr @__rts_hal_wheel_accum, align 4
  %nw = add i32 %old, %w32
  store i32 %nw, ptr @__rts_hal_wheel_accum, align 4
  ret i64 0
chk_raw:
  %is_raw = icmp eq i32 %msg, 255
  br i1 %is_raw, label %do_raw, label %def_p
do_raw:
  store i32 64, ptr %raw_sz, align 4
  %hraw = inttoptr i64 %lp to ptr
  %rc_raw = call i32 @GetRawInputData(ptr %hraw, i32 268435459, ptr %raw_buf, ptr %raw_sz, i32 24)
  %raw_ok = icmp uge i32 %rc_raw, 44
  br i1 %raw_ok, label %chk_mouse, label %def_p
chk_mouse:
  %rtype = load i32, ptr %raw_buf, align 4
  %is_m = icmp eq i32 %rtype, 0
  br i1 %is_m, label %acc_mouse, label %def_p
acc_mouse:
  %dxp = getelementptr inbounds i8, ptr %raw_buf, i64 36
  %dyp = getelementptr inbounds i8, ptr %raw_buf, i64 40
  %rdx = load i32, ptr %dxp, align 4
  %rdy = load i32, ptr %dyp, align 4
  %odx = load i32, ptr @__rts_hal_raw_dx, align 4
  %ody = load i32, ptr @__rts_hal_raw_dy, align 4
  %ndx = add i32 %odx, %rdx
  %ndy = add i32 %ody, %rdy
  store i32 %ndx, ptr @__rts_hal_raw_dx, align 4
  store i32 %ndy, ptr @__rts_hal_raw_dy, align 4
  ret i64 0
def_p:
  %r = call i64 @DefWindowProcA(ptr %hwnd, i32 %msg, i64 %wp, i64 %lp)
  ret i64 %r
}

define internal i1 @__rts_window_open_fullscreen(ptr %w, ptr %title, i32 %req_w, i32 %req_h) #0 {
entry:
  %is_smk = call i1 @__rts_window_is_smoke_test(ptr %w)
  br i1 %is_smk, label %smk_hl, label %full_init
smk_hl:
  %hl_ok = call i1 @__rts_window_open_headless(ptr %w, i32 %req_w, i32 %req_h, i32 5)
  ret i1 %hl_ok
full_init:
  %hl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 5
  store i8 0, ptr %hl_p, align 1
  %fl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 4
  store i32 0, ptr %fl_p, align 4
  %fs_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 7
  store i8 1, ptr %fs_p, align 1
  %cl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 8
  store i8 0, ptr %cl_p, align 1
  %cv_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 9
  store i8 1, ptr %cv_p, align 1
  %need_w = icmp sle i32 %req_w, 0
  br i1 %need_w, label %q_w, label %got_w
q_w:
  %sys_w = call i32 @GetSystemMetrics(i32 0)
  br label %got_w
got_w:
  %sw0 = phi i32 [ %req_w, %full_init ], [ %sys_w, %q_w ]
  %need_h = icmp sle i32 %req_h, 0
  br i1 %need_h, label %q_h, label %got_h
q_h:
  %sys_h = call i32 @GetSystemMetrics(i32 1)
  br label %got_h
got_h:
  %sh0 = phi i32 [ %req_h, %got_w ], [ %sys_h, %q_h ]
  %w_hi = icmp sgt i32 %sw0, 3840
  %sw1 = select i1 %w_hi, i32 3840, i32 %sw0
  %w_lo = icmp sle i32 %sw1, 0
  %sw = select i1 %w_lo, i32 1280, i32 %sw1
  %h_hi = icmp sgt i32 %sh0, 2160
  %sh1 = select i1 %h_hi, i32 2160, i32 %sh0
  %h_lo = icmp sle i32 %sh1, 0
  %sh = select i1 %h_lo, i32 720, i32 %sh1
  %hinst = call ptr @GetModuleHandleA(ptr null)
  %wc = alloca %rts_wndclassexa_t, align 8
  store %rts_wndclassexa_t zeroinitializer, ptr %wc, align 8
  %cb_ptr = getelementptr %rts_wndclassexa_t, ptr null, i32 1
  %cb_sz = ptrtoint ptr %cb_ptr to i32
  %wc_cb = getelementptr inbounds %rts_wndclassexa_t, ptr %wc, i32 0, i32 0
  store i32 %cb_sz, ptr %wc_cb, align 4
  %wc_wp = getelementptr inbounds %rts_wndclassexa_t, ptr %wc, i32 0, i32 2
  store ptr @__rts_hal_wndproc, ptr %wc_wp, align 8
  %wc_hi = getelementptr inbounds %rts_wndclassexa_t, ptr %wc, i32 0, i32 5
  store ptr %hinst, ptr %wc_hi, align 8
  %wc_cn = getelementptr inbounds %rts_wndclassexa_t, ptr %wc, i32 0, i32 10
  store ptr @.str.hal_cls, ptr %wc_cn, align 8
  %cls_atom = call i16 @RegisterClassExA(ptr %wc)
  %t_null = icmp eq ptr %title, null
  %t_use = select i1 %t_null, ptr @.str.hal_cls, ptr %title
  %hwnd = call ptr @CreateWindowExA(i32 262144, ptr @.str.hal_cls, ptr %t_use, i32 -1879048192, i32 0, i32 0, i32 %sw, i32 %sh, ptr null, ptr null, ptr %hinst, ptr null)
  %ok = icmp ne ptr %hwnd, null
  br i1 %ok, label %opened, label %fail
opened:
  %hdc = call ptr @GetDC(ptr %hwnd)
  %f0 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 0
  store ptr %hwnd, ptr %f0, align 8
  %f1 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 1
  store ptr %hdc, ptr %f1, align 8
  %f2 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 2
  store i32 %sw, ptr %f2, align 4
  %f3 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 3
  store i32 %sh, ptr %f3, align 4
  %f6 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 6
  store i8 1, ptr %f6, align 1
  store ptr %hwnd, ptr @__rts_hal_locked_hwnd, align 8
  ret i1 true
fail:
  ret i1 false
}

define internal i1 @__rts_window_open_windowed(ptr %w, ptr %title, i32 %req_w, i32 %req_h) #0 {
entry:
  %is_smk = call i1 @__rts_window_is_smoke_test(ptr %w)
  br i1 %is_smk, label %smk_hl, label %win_init
smk_hl:
  %hl_ok = call i1 @__rts_window_open_headless(ptr %w, i32 %req_w, i32 %req_h, i32 5)
  ret i1 %hl_ok
win_init:
  %hl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 5
  store i8 0, ptr %hl_p, align 1
  %fl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 4
  store i32 0, ptr %fl_p, align 4
  %fs_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 7
  store i8 0, ptr %fs_p, align 1
  %cl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 8
  store i8 0, ptr %cl_p, align 1
  %cv_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 9
  store i8 1, ptr %cv_p, align 1
  %w_le0 = icmp sle i32 %req_w, 0
  %sw0 = select i1 %w_le0, i32 1280, i32 %req_w
  %h_le0 = icmp sle i32 %req_h, 0
  %sh0 = select i1 %h_le0, i32 720, i32 %req_h
  %w_hi = icmp sgt i32 %sw0, 3840
  %sw = select i1 %w_hi, i32 3840, i32 %sw0
  %h_hi = icmp sgt i32 %sh0, 2160
  %sh = select i1 %h_hi, i32 2160, i32 %sh0
  %hinst = call ptr @GetModuleHandleA(ptr null)
  %wc = alloca %rts_wndclassexa_t, align 8
  store %rts_wndclassexa_t zeroinitializer, ptr %wc, align 8
  %cb_ptr = getelementptr %rts_wndclassexa_t, ptr null, i32 1
  %cb_sz = ptrtoint ptr %cb_ptr to i32
  %wc_cb = getelementptr inbounds %rts_wndclassexa_t, ptr %wc, i32 0, i32 0
  store i32 %cb_sz, ptr %wc_cb, align 4
  %wc_wp = getelementptr inbounds %rts_wndclassexa_t, ptr %wc, i32 0, i32 2
  store ptr @__rts_hal_wndproc, ptr %wc_wp, align 8
  %wc_hi = getelementptr inbounds %rts_wndclassexa_t, ptr %wc, i32 0, i32 5
  store ptr %hinst, ptr %wc_hi, align 8
  %wc_cn = getelementptr inbounds %rts_wndclassexa_t, ptr %wc, i32 0, i32 10
  store ptr @.str.hal_cls, ptr %wc_cn, align 8
  %cls_atom = call i16 @RegisterClassExA(ptr %wc)
  %wr = alloca %rts_rect_t, align 4
  %wr0 = getelementptr inbounds %rts_rect_t, ptr %wr, i32 0, i32 0
  store i32 0, ptr %wr0, align 4
  %wr1 = getelementptr inbounds %rts_rect_t, ptr %wr, i32 0, i32 1
  store i32 0, ptr %wr1, align 4
  %wr2 = getelementptr inbounds %rts_rect_t, ptr %wr, i32 0, i32 2
  store i32 %sw, ptr %wr2, align 4
  %wr3 = getelementptr inbounds %rts_rect_t, ptr %wr, i32 0, i32 3
  store i32 %sh, ptr %wr3, align 4
  %adj = call i32 @AdjustWindowRect(ptr %wr, i32 13565952, i32 0)
  %r_l = load i32, ptr %wr0, align 4
  %r_t = load i32, ptr %wr1, align 4
  %r_r = load i32, ptr %wr2, align 4
  %r_b = load i32, ptr %wr3, align 4
  %win_w = sub i32 %r_r, %r_l
  %win_h = sub i32 %r_b, %r_t
  %t_null = icmp eq ptr %title, null
  %t_use = select i1 %t_null, ptr @.str.hal_cls, ptr %title
  %hwnd = call ptr @CreateWindowExA(i32 262144, ptr @.str.hal_cls, ptr %t_use, i32 282001408, i32 -2147483648, i32 -2147483648, i32 %win_w, i32 %win_h, ptr null, ptr null, ptr %hinst, ptr null)
  %ok = icmp ne ptr %hwnd, null
  br i1 %ok, label %opened, label %fail
opened:
  %hdc = call ptr @GetDC(ptr %hwnd)
  %f0 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 0
  store ptr %hwnd, ptr %f0, align 8
  %f1 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 1
  store ptr %hdc, ptr %f1, align 8
  %f2 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 2
  store i32 %sw, ptr %f2, align 4
  %f3 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 3
  store i32 %sh, ptr %f3, align 4
  %f6 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 6
  store i8 1, ptr %f6, align 1
  store ptr %hwnd, ptr @__rts_hal_locked_hwnd, align 8
  ret i1 true
fail:
  ret i1 false
}

define internal i1 @__rts_window_open_headless(ptr %w, i32 %req_w, i32 %req_h, i32 %max_frames) #0 {
entry:
  %f0 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 0
  store ptr null, ptr %f0, align 8
  %f1 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 1
  store ptr null, ptr %f1, align 8
  %w_le0 = icmp sle i32 %req_w, 0
  %sw = select i1 %w_le0, i32 1280, i32 %req_w
  %h_le0 = icmp sle i32 %req_h, 0
  %sh = select i1 %h_le0, i32 720, i32 %req_h
  %fl_z = icmp eq i32 %max_frames, 0
  %fl = select i1 %fl_z, i32 1, i32 %max_frames
  %f2 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 2
  store i32 %sw, ptr %f2, align 4
  %f3 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 3
  store i32 %sh, ptr %f3, align 4
  %f4 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 4
  store i32 %fl, ptr %f4, align 4
  %f5 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 5
  store i8 1, ptr %f5, align 1
  %f6 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 6
  store i8 1, ptr %f6, align 1
  %f7 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 7
  store i8 0, ptr %f7, align 1
  %f8 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 8
  store i8 0, ptr %f8, align 1
  %f9 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 9
  store i8 1, ptr %f9, align 1
  ret i1 true
}

define internal void @__rts_window_set_fullscreen(ptr %w, i1 %enabled) #0 {
entry:
  %eb = zext i1 %enabled to i8
  %f7 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 7
  store i8 %eb, ptr %f7, align 1
  %hl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 5
  %hl = load i8, ptr %hl_p, align 1
  %is_hl = icmp ne i8 %hl, 0
  %hwnd_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 0
  %hwnd = load ptr, ptr %hwnd_p, align 8
  %no_hwnd = icmp eq ptr %hwnd, null
  %skip = or i1 %is_hl, %no_hwnd
  br i1 %skip, label %done, label %apply
apply:
  br i1 %enabled, label %go_fs, label %go_win
go_fs:
  %sw = call i32 @GetSystemMetrics(i32 0)
  %sh = call i32 @GetSystemMetrics(i32 1)
  %s0 = call i64 @SetWindowLongPtrA(ptr %hwnd, i32 -16, i64 -1879048192)
  %p0 = call i32 @SetWindowPos(ptr %hwnd, ptr null, i32 0, i32 0, i32 %sw, i32 %sh, i32 96)
  %f2 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 2
  store i32 %sw, ptr %f2, align 4
  %f3 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 3
  store i32 %sh, ptr %f3, align 4
  br label %done
go_win:
  %f2r = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 2
  %cw = load i32, ptr %f2r, align 4
  %f3r = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 3
  %ch = load i32, ptr %f3r, align 4
  %w_ok0 = icmp sgt i32 %cw, 0
  %w_ok1 = icmp slt i32 %cw, 3840
  %w_ok = and i1 %w_ok0, %w_ok1
  %ww = select i1 %w_ok, i32 %cw, i32 1280
  %h_ok0 = icmp sgt i32 %ch, 0
  %h_ok1 = icmp slt i32 %ch, 2160
  %h_ok = and i1 %h_ok0, %h_ok1
  %wh = select i1 %h_ok, i32 %ch, i32 720
  %s1 = call i64 @SetWindowLongPtrA(ptr %hwnd, i32 -16, i64 282001408)
  %p1 = call i32 @SetWindowPos(ptr %hwnd, ptr null, i32 80, i32 60, i32 %ww, i32 %wh, i32 96)
  br label %done
done:
  ret void
}

define internal void @__rts_window_set_cursor_locked(ptr %w, i1 %locked) #0 {
entry:
  %lb = zext i1 %locked to i8
  %f8 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 8
  store i8 %lb, ptr %f8, align 1
  store i8 %lb, ptr @__rts_hal_cursor_locked, align 1
  %hwnd_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 0
  %hwnd = load ptr, ptr %hwnd_p, align 8
  store ptr %hwnd, ptr @__rts_hal_locked_hwnd, align 8
  %hl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 5
  %hl = load i8, ptr %hl_p, align 1
  %is_hl = icmp ne i8 %hl, 0
  %no_hwnd = icmp eq ptr %hwnd, null
  %skip = or i1 %is_hl, %no_hwnd
  br i1 %skip, label %done, label %apply
apply:
  br i1 %locked, label %do_lock, label %do_unlock
do_lock:
  %rc = alloca %rts_rect_t, align 4
  %gcr = call i32 @GetClientRect(ptr %hwnd, ptr %rc)
  %ok = icmp ne i32 %gcr, 0
  br i1 %ok, label %clip, label %done
clip:
  %r0p = getelementptr inbounds %rts_rect_t, ptr %rc, i32 0, i32 0
  %r1p = getelementptr inbounds %rts_rect_t, ptr %rc, i32 0, i32 1
  %r2p = getelementptr inbounds %rts_rect_t, ptr %rc, i32 0, i32 2
  %r3p = getelementptr inbounds %rts_rect_t, ptr %rc, i32 0, i32 3
  %l = load i32, ptr %r0p, align 4
  %t = load i32, ptr %r1p, align 4
  %r = load i32, ptr %r2p, align 4
  %b = load i32, ptr %r3p, align 4
  %tl = alloca %rts_point_t, align 4
  %tlx = getelementptr inbounds %rts_point_t, ptr %tl, i32 0, i32 0
  %tly = getelementptr inbounds %rts_point_t, ptr %tl, i32 0, i32 1
  store i32 %l, ptr %tlx, align 4
  store i32 %t, ptr %tly, align 4
  %brp = alloca %rts_point_t, align 4
  %brx = getelementptr inbounds %rts_point_t, ptr %brp, i32 0, i32 0
  %bry = getelementptr inbounds %rts_point_t, ptr %brp, i32 0, i32 1
  store i32 %r, ptr %brx, align 4
  store i32 %b, ptr %bry, align 4
  %c0 = call i32 @ClientToScreen(ptr %hwnd, ptr %tl)
  %c1 = call i32 @ClientToScreen(ptr %hwnd, ptr %brp)
  %sx0 = load i32, ptr %tlx, align 4
  %sy0 = load i32, ptr %tly, align 4
  %sx1 = load i32, ptr %brx, align 4
  %sy1 = load i32, ptr %bry, align 4
  %cr = alloca %rts_rect_t, align 4
  %cr0 = getelementptr inbounds %rts_rect_t, ptr %cr, i32 0, i32 0
  %cr1 = getelementptr inbounds %rts_rect_t, ptr %cr, i32 0, i32 1
  %cr2 = getelementptr inbounds %rts_rect_t, ptr %cr, i32 0, i32 2
  %cr3 = getelementptr inbounds %rts_rect_t, ptr %cr, i32 0, i32 3
  store i32 %sx0, ptr %cr0, align 4
  store i32 %sy0, ptr %cr1, align 4
  store i32 %sx1, ptr %cr2, align 4
  store i32 %sy1, ptr %cr3, align 4
  %cc = call i32 @ClipCursor(ptr %cr)
  %sumx = add i32 %sx0, %sx1
  %sumy = add i32 %sy0, %sy1
  %cx = sdiv i32 %sumx, 2
  %cy = sdiv i32 %sumy, 2
  %scp = call i32 @SetCursorPos(i32 %cx, i32 %cy)
  br label %done
do_unlock:
  %cu = call i32 @ClipCursor(ptr null)
  br label %done
done:
  ret void
}

define internal void @__rts_window_set_cursor_visible(ptr %w, i1 %visible) #0 {
entry:
  %vb = zext i1 %visible to i8
  %f9 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 9
  %cur = load i8, ptr %f9, align 1
  %same = icmp eq i8 %cur, %vb
  br i1 %same, label %done, label %upd
upd:
  store i8 %vb, ptr %f9, align 1
  %hl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 5
  %hl = load i8, ptr %hl_p, align 1
  %is_hl = icmp ne i8 %hl, 0
  br i1 %is_hl, label %done, label %call_api
call_api:
  %vi = zext i1 %visible to i32
  %sc = call i32 @ShowCursor(i32 %vi)
  br label %done
done:
  ret void
}

%rts_rawinputdev_t = type { i16, i16, i32, ptr }

define internal void @__rts_window_set_raw_mouse_input(ptr %w, i1 %enabled) #0 {
entry:
  %rid = alloca %rts_rawinputdev_t, align 8
  %f10 = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 10
  %eb = zext i1 %enabled to i8
  store i8 %eb, ptr %f10, align 1
  %hl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 5
  %hl = load i8, ptr %hl_p, align 1
  %is_hl = icmp ne i8 %hl, 0
  %hwnd_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 0
  %hwnd = load ptr, ptr %hwnd_p, align 8
  %no_hw = icmp eq ptr %hwnd, null
  %skip = or i1 %is_hl, %no_hw
  br i1 %skip, label %done, label %reg
reg:
  %p0 = getelementptr inbounds %rts_rawinputdev_t, ptr %rid, i32 0, i32 0
  %p1 = getelementptr inbounds %rts_rawinputdev_t, ptr %rid, i32 0, i32 1
  %p2 = getelementptr inbounds %rts_rawinputdev_t, ptr %rid, i32 0, i32 2
  %p3 = getelementptr inbounds %rts_rawinputdev_t, ptr %rid, i32 0, i32 3
  store i16 1, ptr %p0, align 2
  store i16 2, ptr %p1, align 2
  %flg = select i1 %enabled, i32 0, i32 1
  %tgt = select i1 %enabled, ptr %hwnd, ptr null
  store i32 %flg, ptr %p2, align 4
  store ptr %tgt, ptr %p3, align 8
  %ok = call i32 @RegisterRawInputDevices(ptr %rid, i32 1, i32 16)
  br label %done
done:
  ret void
}

define internal void @__rts_window_draw_rect(ptr %w, i32 %x, i32 %y, i32 %rw, i32 %rh, i32 %argb) #0 {
entry:
  %hl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 5
  %hl = load i8, ptr %hl_p, align 1
  %is_hl = icmp ne i8 %hl, 0
  br i1 %is_hl, label %done, label %chk
chk:
  %hdc_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 1
  %hdc = load ptr, ptr %hdc_p, align 8
  %no_hdc = icmp eq ptr %hdc, null
  %bw = icmp sle i32 %rw, 0
  %bh = icmp sle i32 %rh, 0
  %b0 = or i1 %no_hdc, %bw
  %bad = or i1 %b0, %bh
  br i1 %bad, label %done, label %draw
draw:
  %rc = alloca %rts_rect_t, align 4
  %r0 = getelementptr inbounds %rts_rect_t, ptr %rc, i32 0, i32 0
  %r1 = getelementptr inbounds %rts_rect_t, ptr %rc, i32 0, i32 1
  %r2 = getelementptr inbounds %rts_rect_t, ptr %rc, i32 0, i32 2
  %r3 = getelementptr inbounds %rts_rect_t, ptr %rc, i32 0, i32 3
  store i32 %x, ptr %r0, align 4
  store i32 %y, ptr %r1, align 4
  %x2 = add i32 %x, %rw
  %y2 = add i32 %y, %rh
  store i32 %x2, ptr %r2, align 4
  store i32 %y2, ptr %r3, align 4
  %r_sh = lshr i32 %argb, 16
  %r_b = and i32 %r_sh, 255
  %g_sh = lshr i32 %argb, 8
  %g_b = and i32 %g_sh, 255
  %g_up = shl i32 %g_b, 8
  %b_b = and i32 %argb, 255
  %b_up = shl i32 %b_b, 16
  %rg = or i32 %r_b, %g_up
  %cref = or i32 %rg, %b_up
  %br = call ptr @CreateSolidBrush(i32 %cref)
  %has_br = icmp ne ptr %br, null
  br i1 %has_br, label %fill, label %done
fill:
  %fr = call i32 @FillRect(ptr %hdc, ptr %rc, ptr %br)
  %del = call i32 @DeleteObject(ptr %br)
  br label %done
done:
  ret void
}

define internal void @__rts_window_draw_text_scaled(ptr %w, i32 %x, i32 %y, i32 %scale, i32 %argb, ptr %text) #0 {
entry:
  %hl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 5
  %hl = load i8, ptr %hl_p, align 1
  %is_hl = icmp ne i8 %hl, 0
  br i1 %is_hl, label %done, label %chk
chk:
  %hdc_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 1
  %hdc = load ptr, ptr %hdc_p, align 8
  %no_hdc = icmp eq ptr %hdc, null
  %no_txt = icmp eq ptr %text, null
  %bad = or i1 %no_hdc, %no_txt
  br i1 %bad, label %done, label %draw
draw:
  %pos_s = icmp sgt i32 %scale, 0
  %h0 = mul i32 %scale, 10
  %fh = select i1 %pos_s, i32 %h0, i32 14
  %neg_h = sub i32 0, %fh
  %font = call ptr @CreateFontA(i32 %neg_h, i32 0, i32 0, i32 0, i32 700, i32 0, i32 0, i32 0, i32 1, i32 0, i32 0, i32 3, i32 49, ptr @.str.hal_font)
  %has_f = icmp ne ptr %font, null
  br i1 %has_f, label %sel_f, label %no_f
sel_f:
  %old0 = call ptr @SelectObject(ptr %hdc, ptr %font)
  br label %paint
no_f:
  br label %paint
paint:
  %old = phi ptr [ %old0, %sel_f ], [ null, %no_f ]
  %bk = call i32 @SetBkMode(ptr %hdc, i32 1)
  %r_sh = lshr i32 %argb, 16
  %r_b = and i32 %r_sh, 255
  %g_sh = lshr i32 %argb, 8
  %g_b = and i32 %g_sh, 255
  %g_up = shl i32 %g_b, 8
  %b_b = and i32 %argb, 255
  %b_up = shl i32 %b_b, 16
  %rg = or i32 %r_b, %g_up
  %cref = or i32 %rg, %b_up
  %tc = call i32 @SetTextColor(ptr %hdc, i32 %cref)
  %len64 = call i64 @strlen(ptr %text)
  %len32 = trunc i64 %len64 to i32
  %to = call i32 @TextOutA(ptr %hdc, i32 %x, i32 %y, ptr %text, i32 %len32)
  br i1 %has_f, label %cleanup, label %done
cleanup:
  %has_old = icmp ne ptr %old, null
  br i1 %has_old, label %rest_old, label %del_f
rest_old:
  %unused0 = call ptr @SelectObject(ptr %hdc, ptr %old)
  br label %del_f
del_f:
  %unused1 = call i32 @DeleteObject(ptr %font)
  br label %done
done:
  ret void
}

define internal void @__rts_window_draw_blit_rgba(ptr %w, i32 %dst_x, i32 %dst_y, i32 %src_w, i32 %src_h, %rts_slice_t %src) #0 {
entry:
  %hl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 5
  %hl = load i8, ptr %hl_p, align 1
  %is_hl = icmp ne i8 %hl, 0
  br i1 %is_hl, label %done, label %chk
chk:
  %hdc_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 1
  %hdc = load ptr, ptr %hdc_p, align 8
  %s_ptr = extractvalue %rts_slice_t %src, 0
  %s_len = extractvalue %rts_slice_t %src, 1
  %no_hdc = icmp eq ptr %hdc, null
  %no_ptr = icmp eq ptr %s_ptr, null
  %bw = icmp sle i32 %src_w, 0
  %bh = icmp sle i32 %src_h, 0
  %b0 = or i1 %no_hdc, %no_ptr
  %b1 = or i1 %bw, %bh
  %bad = or i1 %b0, %b1
  br i1 %bad, label %done, label %chk_len
chk_len:
  %w64 = sext i32 %src_w to i64
  %h64 = sext i32 %src_h to i64
  %need = mul i64 %w64, %h64
  %enough = icmp uge i64 %s_len, %need
  br i1 %enough, label %blit, label %done
blit:
  %bmi = alloca %rts_bmiheader_t, align 4
  store %rts_bmiheader_t zeroinitializer, ptr %bmi, align 4
  %b0p = getelementptr inbounds %rts_bmiheader_t, ptr %bmi, i32 0, i32 0
  store i32 40, ptr %b0p, align 4
  %b1p = getelementptr inbounds %rts_bmiheader_t, ptr %bmi, i32 0, i32 1
  store i32 %src_w, ptr %b1p, align 4
  %neg_h = sub i32 0, %src_h
  %b2p = getelementptr inbounds %rts_bmiheader_t, ptr %bmi, i32 0, i32 2
  store i32 %neg_h, ptr %b2p, align 4
  %b3p = getelementptr inbounds %rts_bmiheader_t, ptr %bmi, i32 0, i32 3
  store i16 1, ptr %b3p, align 2
  %b4p = getelementptr inbounds %rts_bmiheader_t, ptr %bmi, i32 0, i32 4
  store i16 32, ptr %b4p, align 2
  %blitted = call i32 @StretchDIBits(ptr %hdc, i32 %dst_x, i32 %dst_y, i32 %src_w, i32 %src_h, i32 0, i32 0, i32 %src_w, i32 %src_h, ptr %s_ptr, ptr %bmi, i32 0, i32 13369376)
  br label %done
done:
  ret void
}

define internal i32 @__rts_window_width(ptr %w) #0 {
entry:
  %p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 2
  %v = load i32, ptr %p, align 4
  ret i32 %v
}

define internal i32 @__rts_window_height(ptr %w) #0 {
entry:
  %p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 3
  %v = load i32, ptr %p, align 4
  ret i32 %v
}

define internal i64 @__rts_window_native_handle(ptr %w) #0 {
entry:
  %wn = icmp eq ptr %w, null
  br i1 %wn, label %ret0, label %ld
ld:
  %hp = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 0
  %hv = load ptr, ptr %hp, align 8
  %hi = ptrtoint ptr %hv to i64
  ret i64 %hi
ret0:
  ret i64 0
}

define internal i1 @__rts_window_poll_events(ptr %w) #0 {
entry:
  %open_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 6
  %open_v = load i8, ptr %open_p, align 1
  %is_open = icmp ne i8 %open_v, 0
  br i1 %is_open, label %chk_hl, label %ret_false
chk_hl:
  %hl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 5
  %hl_v = load i8, ptr %hl_p, align 1
  %is_hl = icmp ne i8 %hl_v, 0
  br i1 %is_hl, label %hl_step, label %win_loop
hl_step:
  %fl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 4
  %fl = load i32, ptr %fl_p, align 4
  %zero = icmp eq i32 %fl, 0
  br i1 %zero, label %close_hl, label %dec_hl
close_hl:
  store i8 0, ptr %open_p, align 1
  ret i1 false
dec_hl:
  %fl_next = sub i32 %fl, 1
  store i32 %fl_next, ptr %fl_p, align 4
  ret i1 true
win_loop:
  %msg = alloca %rts_msg_t, align 8
  br label %peek
peek:
  %has = call i32 @PeekMessageA(ptr %msg, ptr null, i32 0, i32 0, i32 1)
  %has_b = icmp ne i32 %has, 0
  br i1 %has_b, label %disp, label %ret_true
disp:
  %mid_p = getelementptr inbounds %rts_msg_t, ptr %msg, i32 0, i32 1
  %mid = load i32, ptr %mid_p, align 4
  %is_quit = icmp eq i32 %mid, 18
  br i1 %is_quit, label %close_hl, label %proc_msg
proc_msg:
  %tm = call i32 @TranslateMessage(ptr %msg)
  %dm = call i64 @DispatchMessageA(ptr %msg)
  br label %peek
ret_true:
  ret i1 true
ret_false:
  ret i1 false
}

define internal void @__rts_window_present_rgba(ptr %w, %rts_slice_t %fb) #0 {
entry:
  %hl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 5
  %hl = load i8, ptr %hl_p, align 1
  %is_hl = icmp ne i8 %hl, 0
  br i1 %is_hl, label %done, label %chk_hdc
chk_hdc:
  %hdc_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 1
  %hdc = load ptr, ptr %hdc_p, align 8
  %fb_ptr = extractvalue %rts_slice_t %fb, 0
  %no_hdc = icmp eq ptr %hdc, null
  %no_fb = icmp eq ptr %fb_ptr, null
  %bad_ptr = or i1 %no_hdc, %no_fb
  br i1 %bad_ptr, label %done, label %chk_dim
chk_dim:
  %wp = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 2
  %wv = load i32, ptr %wp, align 4
  %hp = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 3
  %hv = load i32, ptr %hp, align 4
  %w_ok = icmp sgt i32 %wv, 0
  %h_ok = icmp sgt i32 %hv, 0
  %dim_ok = and i1 %w_ok, %h_ok
  br i1 %dim_ok, label %blit, label %done
blit:
  %bmi = alloca %rts_bmiheader_t, align 4
  store %rts_bmiheader_t zeroinitializer, ptr %bmi, align 4
  %b0 = getelementptr inbounds %rts_bmiheader_t, ptr %bmi, i32 0, i32 0
  store i32 40, ptr %b0, align 4
  %b1 = getelementptr inbounds %rts_bmiheader_t, ptr %bmi, i32 0, i32 1
  store i32 %wv, ptr %b1, align 4
  %neg_h = sub i32 0, %hv
  %b2 = getelementptr inbounds %rts_bmiheader_t, ptr %bmi, i32 0, i32 2
  store i32 %neg_h, ptr %b2, align 4
  %b3 = getelementptr inbounds %rts_bmiheader_t, ptr %bmi, i32 0, i32 3
  store i16 1, ptr %b3, align 2
  %b4 = getelementptr inbounds %rts_bmiheader_t, ptr %bmi, i32 0, i32 4
  store i16 32, ptr %b4, align 2
  %blitted = call i32 @StretchDIBits(ptr %hdc, i32 0, i32 0, i32 %wv, i32 %hv, i32 0, i32 0, i32 %wv, i32 %hv, ptr %fb_ptr, ptr %bmi, i32 0, i32 13369376)
  br label %done
done:
  ret void
}

define internal void @__rts_window_draw_text(ptr %w, i32 %x, i32 %y, i32 %argb, ptr %text) #0 {
entry:
  %hl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 5
  %hl = load i8, ptr %hl_p, align 1
  %is_hl = icmp ne i8 %hl, 0
  br i1 %is_hl, label %done, label %chk
chk:
  %hdc_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 1
  %hdc = load ptr, ptr %hdc_p, align 8
  %no_hdc = icmp eq ptr %hdc, null
  %no_txt = icmp eq ptr %text, null
  %bad = or i1 %no_hdc, %no_txt
  br i1 %bad, label %done, label %draw
draw:
  %bk = call i32 @SetBkMode(ptr %hdc, i32 1)
  %r_sh = lshr i32 %argb, 16
  %r_b = and i32 %r_sh, 255
  %g_sh = lshr i32 %argb, 8
  %g_b = and i32 %g_sh, 255
  %g_up = shl i32 %g_b, 8
  %b_b = and i32 %argb, 255
  %b_up = shl i32 %b_b, 16
  %rg = or i32 %r_b, %g_up
  %cref = or i32 %rg, %b_up
  %tc = call i32 @SetTextColor(ptr %hdc, i32 %cref)
  %len64 = call i64 @strlen(ptr %text)
  %len32 = trunc i64 %len64 to i32
  %to = call i32 @TextOutA(ptr %hdc, i32 %x, i32 %y, ptr %text, i32 %len32)
  br label %done
done:
  ret void
}

define internal void @__rts_window_close(ptr %w) #0 {
entry:
  %cl_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 8
  %cl_v = load i8, ptr %cl_p, align 1
  %is_locked = icmp ne i8 %cl_v, 0
  br i1 %is_locked, label %unlock_c, label %chk_vis
unlock_c:
  call void @__rts_window_set_cursor_locked(ptr %w, i1 false)
  br label %chk_vis
chk_vis:
  %cv_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 9
  %cv_v = load i8, ptr %cv_p, align 1
  %is_hid = icmp eq i8 %cv_v, 0
  br i1 %is_hid, label %show_c, label %cont_close
show_c:
  call void @__rts_window_set_cursor_visible(ptr %w, i1 true)
  br label %cont_close
cont_close:
  %hwnd_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 0
  %hwnd = load ptr, ptr %hwnd_p, align 8
  %lk_hwnd = load ptr, ptr @__rts_hal_locked_hwnd, align 8
  %same_lk = icmp eq ptr %hwnd, %lk_hwnd
  br i1 %same_lk, label %clr_lk, label %chk_hw
clr_lk:
  store ptr null, ptr @__rts_hal_locked_hwnd, align 8
  br label %chk_hw
chk_hw:
  %hdc_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 1
  %hdc = load ptr, ptr %hdc_p, align 8
  %has_hwnd = icmp ne ptr %hwnd, null
  br i1 %has_hwnd, label %rel_dc, label %zero_out
rel_dc:
  %has_hdc = icmp ne ptr %hdc, null
  br i1 %has_hdc, label %do_rel, label %do_dest
do_rel:
  %r0 = call i32 @ReleaseDC(ptr %hwnd, ptr %hdc)
  br label %do_dest
do_dest:
  %r1 = call i32 @DestroyWindow(ptr %hwnd)
  br label %zero_out
zero_out:
  store ptr null, ptr %hwnd_p, align 8
  store ptr null, ptr %hdc_p, align 8
  %open_p = getelementptr inbounds %rts_window_host_t, ptr %w, i32 0, i32 6
  store i8 0, ptr %open_p, align 1
  ret void
}

define internal void @__rts_input_poll(ptr %inp) #0 {
entry:
  %prev_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 0
  %curr_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 1
  call void @llvm.memcpy.p0.p0.i64(ptr %prev_p, ptr %curr_p, i64 256, i1 false)
  %ml_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 4
  %ml = load i8, ptr %ml_p, align 1
  %mpl_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 5
  store i8 %ml, ptr %mpl_p, align 1
  %mr_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 23
  %mr = load i8, ptr %mr_p, align 1
  %mpr_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 24
  store i8 %mr, ptr %mpr_p, align 1
  %w_acc = load i32, ptr @__rts_hal_wheel_accum, align 4
  %wh_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 22
  store i32 %w_acc, ptr %wh_p, align 4
  store i32 0, ptr @__rts_hal_wheel_accum, align 4
  %dx_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 20
  %dy_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 21
  store i32 0, ptr %dx_p, align 4
  store i32 0, ptr %dy_p, align 4
  %raw_dx_acc = load i32, ptr @__rts_hal_raw_dx, align 4
  %raw_dy_acc = load i32, ptr @__rts_hal_raw_dy, align 4
  %rdx_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 26
  %rdy_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 27
  store i32 %raw_dx_acc, ptr %rdx_p, align 4
  store i32 %raw_dy_acc, ptr %rdy_p, align 4
  store i32 0, ptr @__rts_hal_raw_dx, align 4
  store i32 0, ptr @__rts_hal_raw_dy, align 4
  %gcb_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 14
  %gcb = load i16, ptr %gcb_p, align 2
  %gpb_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 13
  store i16 %gcb, ptr %gpb_p, align 2
  %vk_slot = alloca i32, align 4
  store i32 0, ptr %vk_slot, align 4
  br label %vk_cond
vk_cond:
  %vk = load i32, ptr %vk_slot, align 4
  %vk_ok = icmp slt i32 %vk, 256
  br i1 %vk_ok, label %vk_body, label %after_vk
vk_body:
  %ks = call i16 @GetAsyncKeyState(i32 %vk)
  %kbit = and i16 %ks, -32768
  %kdown = icmp ne i16 %kbit, 0
  %kbyte = zext i1 %kdown to i8
  %vk64 = sext i32 %vk to i64
  %k_el = getelementptr inbounds [256 x i8], ptr %curr_p, i64 0, i64 %vk64
  store i8 %kbyte, ptr %k_el, align 1
  %vk_n = add i32 %vk, 1
  store i32 %vk_n, ptr %vk_slot, align 4
  br label %vk_cond
after_vk:
  %pt = alloca %rts_point_t, align 4
  %gpos = call i32 @GetCursorPos(ptr %pt)
  %has_pt = icmp ne i32 %gpos, 0
  br i1 %has_pt, label %upd_pt, label %after_pt
upd_pt:
  %px_p = getelementptr inbounds %rts_point_t, ptr %pt, i32 0, i32 0
  %px = load i32, ptr %px_p, align 4
  %py_p = getelementptr inbounds %rts_point_t, ptr %pt, i32 0, i32 1
  %py = load i32, ptr %py_p, align 4
  %mx_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 2
  %my_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 3
  %cl_flg = load i8, ptr @__rts_hal_cursor_locked, align 1
  %lk_hw = load ptr, ptr @__rts_hal_locked_hwnd, align 8
  %fg_hw = call ptr @GetForegroundWindow()
  %lk_on = icmp ne i8 %cl_flg, 0
  %hw_nn = icmp ne ptr %lk_hw, null
  %hw_fg = icmp eq ptr %fg_hw, %lk_hw
  %l0 = and i1 %lk_on, %hw_nn
  %do_lock_mode = and i1 %l0, %hw_fg
  br i1 %do_lock_mode, label %pt_locked, label %pt_free
pt_locked:
  %rc_c = alloca %rts_rect_t, align 4
  %gcr_c = call i32 @GetClientRect(ptr %lk_hw, ptr %rc_c)
  %gcr_ok = icmp ne i32 %gcr_c, 0
  br i1 %gcr_ok, label %pt_center, label %after_pt
pt_center:
  %cr0 = getelementptr inbounds %rts_rect_t, ptr %rc_c, i32 0, i32 0
  %cr1 = getelementptr inbounds %rts_rect_t, ptr %rc_c, i32 0, i32 1
  %cr2 = getelementptr inbounds %rts_rect_t, ptr %rc_c, i32 0, i32 2
  %cr3 = getelementptr inbounds %rts_rect_t, ptr %rc_c, i32 0, i32 3
  %rcl = load i32, ptr %cr0, align 4
  %rct = load i32, ptr %cr1, align 4
  %rcr = load i32, ptr %cr2, align 4
  %rcb = load i32, ptr %cr3, align 4
  %rw = sub i32 %rcr, %rcl
  %rh = sub i32 %rcb, %rct
  %cw0 = sdiv i32 %rw, 2
  %ch0 = sdiv i32 %rh, 2
  %cpt = alloca %rts_point_t, align 4
  %cptx = getelementptr inbounds %rts_point_t, ptr %cpt, i32 0, i32 0
  %cpty = getelementptr inbounds %rts_point_t, ptr %cpt, i32 0, i32 1
  store i32 %cw0, ptr %cptx, align 4
  store i32 %ch0, ptr %cpty, align 4
  %c2s = call i32 @ClientToScreen(ptr %lk_hw, ptr %cpt)
  %sx = load i32, ptr %cptx, align 4
  %sy = load i32, ptr %cpty, align 4
  %dxl = sub i32 %px, %sx
  %dyl = sub i32 %py, %sy
  store i32 %dxl, ptr %dx_p, align 4
  store i32 %dyl, ptr %dy_p, align 4
  %scp2 = call i32 @SetCursorPos(i32 %sx, i32 %sy)
  store i32 %sx, ptr %mx_p, align 4
  store i32 %sy, ptr %my_p, align 4
  br label %after_pt
pt_free:
  %mi_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 25
  %mi_v = load i8, ptr %mi_p, align 1
  %has_mi = icmp ne i8 %mi_v, 0
  %old_mx = load i32, ptr %mx_p, align 4
  %old_my = load i32, ptr %my_p, align 4
  br i1 %has_mi, label %calc_fd, label %save_fp
calc_fd:
  %dxf = sub i32 %px, %old_mx
  %dyf = sub i32 %py, %old_my
  store i32 %dxf, ptr %dx_p, align 4
  store i32 %dyf, ptr %dy_p, align 4
  br label %save_fp
save_fp:
  %pmx_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 18
  %pmy_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 19
  store i32 %old_mx, ptr %pmx_p, align 4
  store i32 %old_my, ptr %pmy_p, align 4
  store i32 %px, ptr %mx_p, align 4
  store i32 %py, ptr %my_p, align 4
  store i8 1, ptr %mi_p, align 1
  br label %after_pt
after_pt:
  %lbtn = call i16 @GetAsyncKeyState(i32 1)
  %lbit = and i16 %lbtn, -32768
  %ldown = icmp ne i16 %lbit, 0
  %lbyte = zext i1 %ldown to i8
  store i8 %lbyte, ptr %ml_p, align 1
  %rbtn = call i16 @GetAsyncKeyState(i32 2)
  %rbit = and i16 %rbtn, -32768
  %rdown = icmp ne i16 %rbit, 0
  %rbyte = zext i1 %rdown to i8
  store i8 %rbyte, ptr %mr_p, align 1
  %xil_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 17
  %xil = load i8, ptr %xil_p, align 1
  %not_loaded = icmp eq i8 %xil, 0
  br i1 %not_loaded, label %load_xi, label %after_load_xi
load_xi:
  store i8 1, ptr %xil_p, align 1
  %xm0 = call ptr @LoadLibraryA(ptr @.str.hal_xi14)
  %xm0_ok = icmp ne ptr %xm0, null
  br i1 %xm0_ok, label %got_xm, label %try_xi91
try_xi91:
  %xm1 = call ptr @LoadLibraryA(ptr @.str.hal_xi91)
  br label %got_xm
got_xm:
  %xm = phi ptr [ %xm0, %load_xi ], [ %xm1, %try_xi91 ]
  %xm_ok = icmp ne ptr %xm, null
  br i1 %xm_ok, label %res_xi, label %after_load_xi
res_xi:
  %fget = call ptr @GetProcAddress(ptr %xm, ptr @.str.hal_xig)
  %fset = call ptr @GetProcAddress(ptr %xm, ptr @.str.hal_xis)
  %fg_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 15
  store ptr %fget, ptr %fg_p, align 8
  %fs_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 16
  store ptr %fset, ptr %fs_p, align 8
  br label %after_load_xi
after_load_xi:
  %gcon_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 6
  store i8 0, ptr %gcon_p, align 1
  %glx_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 7
  store float 0.0, ptr %glx_p, align 4
  %gly_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 8
  store float 0.0, ptr %gly_p, align 4
  %grx_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 9
  store float 0.0, ptr %grx_p, align 4
  %gry_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 10
  store float 0.0, ptr %gry_p, align 4
  %grxa_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 11
  store i8 0, ptr %grxa_p, align 1
  %gfire_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 12
  store i8 0, ptr %gfire_p, align 1
  %glt_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 28
  store float 0.0, ptr %glt_p, align 4
  %grt_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 29
  store float 0.0, ptr %grt_p, align 4
  store i16 0, ptr %gcb_p, align 2
  %xig_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 15
  %xig = load ptr, ptr %xig_p, align 8
  %has_xig = icmp ne ptr %xig, null
  br i1 %has_xig, label %poll_xi, label %done
poll_xi:
  %xs = alloca %rts_xinput_state_t, align 4
  store %rts_xinput_state_t zeroinitializer, ptr %xs, align 4
  %xrc = call i32 %xig(i32 0, ptr %xs)
  %xok = icmp eq i32 %xrc, 0
  br i1 %xok, label %xi_ok, label %done
xi_ok:
  store i8 1, ptr %gcon_p, align 1
  %wb_p = getelementptr inbounds %rts_xinput_state_t, ptr %xs, i32 0, i32 1
  %wb = load i16, ptr %wb_p, align 2
  store i16 %wb, ptr %gcb_p, align 2
  %lt_p = getelementptr inbounds %rts_xinput_state_t, ptr %xs, i32 0, i32 2
  %lt = load i8, ptr %lt_p, align 1
  %lt_f0 = uitofp i8 %lt to float
  %lt_n = fdiv float %lt_f0, 255.0
  store float %lt_n, ptr %glt_p, align 4
  %rt_p = getelementptr inbounds %rts_xinput_state_t, ptr %xs, i32 0, i32 3
  %rt = load i8, ptr %rt_p, align 1
  %rt_f0 = uitofp i8 %rt to float
  %rt_n = fdiv float %rt_f0, 255.0
  store float %rt_n, ptr %grt_p, align 4
  %rt_f = icmp ugt i8 %rt, 45
  %rt_b = zext i1 %rt_f to i8
  store i8 %rt_b, ptr %gfire_p, align 1
  %lx_p = getelementptr inbounds %rts_xinput_state_t, ptr %xs, i32 0, i32 4
  %lx_i = load i16, ptr %lx_p, align 2
  %lx_s = sitofp i16 %lx_i to float
  %lx_n = fdiv float %lx_s, 32767.0
  %lx_abs = call float @llvm.fabs.f32(float %lx_n)
  %lx_dz = fcmp ogt float %lx_abs, 0x3FCEB851E0000000
  %lx_v = select i1 %lx_dz, float %lx_n, float 0.0
  store float %lx_v, ptr %glx_p, align 4
  %ly_p = getelementptr inbounds %rts_xinput_state_t, ptr %xs, i32 0, i32 5
  %ly_i = load i16, ptr %ly_p, align 2
  %ly_s = sitofp i16 %ly_i to float
  %ly_n = fdiv float %ly_s, 32767.0
  %ly_abs = call float @llvm.fabs.f32(float %ly_n)
  %ly_dz = fcmp ogt float %ly_abs, 0x3FCEB851E0000000
  %ly_v = select i1 %ly_dz, float %ly_n, float 0.0
  store float %ly_v, ptr %gly_p, align 4
  %rx_p = getelementptr inbounds %rts_xinput_state_t, ptr %xs, i32 0, i32 6
  %rx_i = load i16, ptr %rx_p, align 2
  %ry_p = getelementptr inbounds %rts_xinput_state_t, ptr %xs, i32 0, i32 7
  %ry_i = load i16, ptr %ry_p, align 2
  %rx_s = sitofp i16 %rx_i to float
  %ry_s = sitofp i16 %ry_i to float
  %rx_n = fdiv float %rx_s, 32767.0
  %ry_n = fdiv float %ry_s, 32767.0
  %rx2 = fmul float %rx_n, %rx_n
  %ry2 = fmul float %ry_n, %ry_n
  %rsum = fadd float %rx2, %ry2
  %rmag = call float @llvm.sqrt.f32(float %rsum)
  %r_act = fcmp ogt float %rmag, 0x3FD0A3D700000000
  br i1 %r_act, label %set_aim, label %done
set_aim:
  %rx_u = fdiv float %rx_n, %rmag
  %ry_u = fdiv float %ry_n, %rmag
  store float %rx_u, ptr %grx_p, align 4
  store float %ry_u, ptr %gry_p, align 4
  store i8 1, ptr %grxa_p, align 1
  br label %done
done:
  ret void
}

define internal i1 @__rts_input_is_key_down(ptr %inp, i32 %vk) #0 {
entry:
  %ok = icmp ult i32 %vk, 256
  br i1 %ok, label %rd, label %no
rd:
  %curr_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 1
  %idx64 = zext i32 %vk to i64
  %el = getelementptr inbounds [256 x i8], ptr %curr_p, i64 0, i64 %idx64
  %v = load i8, ptr %el, align 1
  %r = icmp ne i8 %v, 0
  ret i1 %r
no:
  ret i1 false
}

define internal i1 @__rts_input_was_key_pressed(ptr %inp, i32 %vk) #0 {
entry:
  %ok = icmp ult i32 %vk, 256
  br i1 %ok, label %rd, label %no
rd:
  %idx64 = zext i32 %vk to i64
  %curr_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 1
  %cel = getelementptr inbounds [256 x i8], ptr %curr_p, i64 0, i64 %idx64
  %cv = load i8, ptr %cel, align 1
  %prev_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 0
  %pel = getelementptr inbounds [256 x i8], ptr %prev_p, i64 0, i64 %idx64
  %pv = load i8, ptr %pel, align 1
  %now_dn = icmp ne i8 %cv, 0
  %was_up = icmp eq i8 %pv, 0
  %r = and i1 %now_dn, %was_up
  ret i1 %r
no:
  ret i1 false
}

define internal i32 @__rts_input_mouse_x(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 2
  %v = load i32, ptr %p, align 4
  ret i32 %v
}

define internal i32 @__rts_input_mouse_y(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 3
  %v = load i32, ptr %p, align 4
  ret i32 %v
}

define internal i32 @__rts_input_mouse_dx(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 20
  %v = load i32, ptr %p, align 4
  ret i32 %v
}

define internal i32 @__rts_input_mouse_dy(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 21
  %v = load i32, ptr %p, align 4
  ret i32 %v
}

define internal i32 @__rts_input_mouse_wheel_delta(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 22
  %v = load i32, ptr %p, align 4
  ret i32 %v
}

define internal i1 @__rts_input_mouse_right_down(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 23
  %v = load i8, ptr %p, align 1
  %r = icmp ne i8 %v, 0
  ret i1 %r
}

define internal i1 @__rts_input_mouse_right_clicked(ptr %inp) #0 {
entry:
  %cp = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 23
  %c = load i8, ptr %cp, align 1
  %pp = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 24
  %p = load i8, ptr %pp, align 1
  %c_b = icmp ne i8 %c, 0
  %p_b = icmp eq i8 %p, 0
  %r = and i1 %c_b, %p_b
  ret i1 %r
}

define internal i1 @__rts_input_mouse_left_down(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 4
  %v = load i8, ptr %p, align 1
  %r = icmp ne i8 %v, 0
  ret i1 %r
}

define internal i1 @__rts_input_mouse_clicked(ptr %inp) #0 {
entry:
  %cp = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 4
  %c = load i8, ptr %cp, align 1
  %pp = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 5
  %p = load i8, ptr %pp, align 1
  %c_b = icmp ne i8 %c, 0
  %p_b = icmp eq i8 %p, 0
  %r = and i1 %c_b, %p_b
  ret i1 %r
}

define internal i1 @__rts_input_gamepad_connected(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 6
  %v = load i8, ptr %p, align 1
  %r = icmp ne i8 %v, 0
  ret i1 %r
}

define internal float @__rts_input_gamepad_move_x(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 7
  %v = load float, ptr %p, align 4
  ret float %v
}

define internal float @__rts_input_gamepad_move_y(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 8
  %v = load float, ptr %p, align 4
  ret float %v
}

define internal i32 @__rts_input_raw_mouse_dx(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 26
  %v = load i32, ptr %p, align 4
  ret i32 %v
}

define internal i32 @__rts_input_raw_mouse_dy(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 27
  %v = load i32, ptr %p, align 4
  ret i32 %v
}

define internal float @__rts_input_gamepad_left_trigger(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 28
  %v = load float, ptr %p, align 4
  ret float %v
}

define internal float @__rts_input_gamepad_right_trigger(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 29
  %v = load float, ptr %p, align 4
  ret float %v
}

define internal float @__rts_input_gamepad_aim_x(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 9
  %v = load float, ptr %p, align 4
  ret float %v
}

define internal float @__rts_input_gamepad_aim_y(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 10
  %v = load float, ptr %p, align 4
  ret float %v
}

define internal i1 @__rts_input_gamepad_aim_active(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 11
  %v = load i8, ptr %p, align 1
  %r = icmp ne i8 %v, 0
  ret i1 %r
}

define internal i1 @__rts_input_gamepad_fire_down(ptr %inp) #0 {
entry:
  %p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 12
  %v = load i8, ptr %p, align 1
  %r = icmp ne i8 %v, 0
  ret i1 %r
}

define internal i1 @__rts_input_was_gamepad_pressed(ptr %inp, i32 %mask) #0 {
entry:
  %m16 = trunc i32 %mask to i16
  %cp = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 14
  %c = load i16, ptr %cp, align 2
  %pp = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 13
  %p = load i16, ptr %pp, align 2
  %cm = and i16 %c, %m16
  %pm = and i16 %p, %m16
  %c_on = icmp ne i16 %cm, 0
  %p_off = icmp eq i16 %pm, 0
  %r = and i1 %c_on, %p_off
  ret i1 %r
}

define internal void @__rts_input_set_vibration(ptr %inp, float %intensity) #0 {
entry:
  %xs_p = getelementptr inbounds %rts_input_device_t, ptr %inp, i32 0, i32 16
  %xis = load ptr, ptr %xs_p, align 8
  %has = icmp ne ptr %xis, null
  br i1 %has, label %send, label %done
send:
  %lo = fcmp olt float %intensity, 0.0
  %c0 = select i1 %lo, float 0.0, float %intensity
  %hi = fcmp ogt float %c0, 1.0
  %c = select i1 %hi, float 1.0, float %c0
  %lf = fmul float %c, 65535.0
  %rf = fmul float %c, 48000.0
  %lw = fptoui float %lf to i16
  %rw = fptoui float %rf to i16
  %vib = alloca %rts_xinput_vib_t, align 2
  %v0 = getelementptr inbounds %rts_xinput_vib_t, ptr %vib, i32 0, i32 0
  store i16 %lw, ptr %v0, align 2
  %v1 = getelementptr inbounds %rts_xinput_vib_t, ptr %vib, i32 0, i32 1
  store i16 %rw, ptr %v1, align 2
  %rc = call i32 %xis(i32 0, ptr %vib)
  br label %done
done:
  ret void
}

define internal i1 @__rts_fs_create_dir(ptr %fs, ptr %path) #0 {
entry:
  %is_null = icmp eq ptr %path, null
  br i1 %is_null, label %ret_false, label %mk
mk:
  %ok = call i32 @CreateDirectoryA(ptr %path, ptr null)
  %ok_b = icmp ne i32 %ok, 0
  br i1 %ok_b, label %ret_true, label %chk_exists
chk_exists:
  %err = call i32 @GetLastError()
  %ex = icmp eq i32 %err, 183
  ret i1 %ex
ret_true:
  ret i1 true
ret_false:
  ret i1 false
}

define internal i1 @__rts_fs_write_text(ptr %fs, ptr %path, ptr %text) #0 {
entry:
  %p_null = icmp eq ptr %path, null
  %t_null = icmp eq ptr %text, null
  %bad = or i1 %p_null, %t_null
  br i1 %bad, label %ret_false, label %open_f
open_f:
  %fp = call ptr @fopen(ptr %path, ptr @.str.hal_wb)
  %f_null = icmp eq ptr %fp, null
  br i1 %f_null, label %ret_false, label %wr
wr:
  %len = call i64 @strlen(ptr %text)
  %has_len = icmp ugt i64 %len, 0
  br i1 %has_len, label %do_wr, label %close_ok
do_wr:
  %w = call i64 @fwrite(ptr %text, i64 1, i64 %len, ptr %fp)
  %cl = call i32 @fclose(ptr %fp)
  %ok = icmp eq i64 %w, %len
  ret i1 %ok
close_ok:
  %cl0 = call i32 @fclose(ptr %fp)
  ret i1 true
ret_false:
  ret i1 false
}

define internal i1 @__rts_fs_write_bytes(ptr %fs, ptr %path, ptr %data, i64 %size) #0 {
entry:
  %p_null = icmp eq ptr %path, null
  %d_null = icmp eq ptr %data, null
  %z_sz = icmp eq i64 %size, 0
  %bad0 = or i1 %p_null, %d_null
  %bad = or i1 %bad0, %z_sz
  br i1 %bad, label %ret_false, label %open_f
open_f:
  %fp = call ptr @fopen(ptr %path, ptr @.str.hal_wb)
  %f_null = icmp eq ptr %fp, null
  br i1 %f_null, label %ret_false, label %wr
wr:
  %w = call i64 @fwrite(ptr %data, i64 1, i64 %size, ptr %fp)
  %cl = call i32 @fclose(ptr %fp)
  %ok = icmp eq i64 %w, %size
  ret i1 %ok
ret_false:
  ret i1 false
}

define internal i1 @__rts_fs_read_bytes(ptr %fs, ptr %path, ptr %out_data, i64 %size) #0 {
entry:
  %p_null = icmp eq ptr %path, null
  %d_null = icmp eq ptr %out_data, null
  %z_sz = icmp eq i64 %size, 0
  %bad0 = or i1 %p_null, %d_null
  %bad = or i1 %bad0, %z_sz
  br i1 %bad, label %ret_false, label %open_f
open_f:
  %fp = call ptr @fopen(ptr %path, ptr @.str.hal_rb)
  %f_null = icmp eq ptr %fp, null
  br i1 %f_null, label %ret_false, label %rd
rd:
  %r = call i64 @fread(ptr %out_data, i64 1, i64 %size, ptr %fp)
  %cl = call i32 @fclose(ptr %fp)
  %ok = icmp eq i64 %r, %size
  ret i1 %ok
ret_false:
  ret i1 false
}

define internal i64 @__rts_fs_read_raw(ptr %fs, ptr %path, ptr %out_data, i64 %max_size) #0 {
entry:
  %p_null = icmp eq ptr %path, null
  %d_null = icmp eq ptr %out_data, null
  %z_sz = icmp eq i64 %max_size, 0
  %bad0 = or i1 %p_null, %d_null
  %bad = or i1 %bad0, %z_sz
  br i1 %bad, label %ret_zero, label %open_f
open_f:
  %fp = call ptr @fopen(ptr %path, ptr @.str.hal_rb)
  %f_null = icmp eq ptr %fp, null
  br i1 %f_null, label %ret_zero, label %rd
rd:
  %r = call i64 @fread(ptr %out_data, i64 1, i64 %max_size, ptr %fp)
  %cl = call i32 @fclose(ptr %fp)
  ret i64 %r
ret_zero:
  ret i64 0
}

@.str.hal_dot = private unnamed_addr constant [2 x i8] c".\00", align 1
@.str.hal_dotdot = private unnamed_addr constant [3 x i8] c"..\00", align 1
@.str.hal_ihdr = private unnamed_addr constant [5 x i8] c"IHDR\00", align 1
@.str.hal_idat = private unnamed_addr constant [5 x i8] c"IDAT\00", align 1
@.str.hal_iend = private unnamed_addr constant [5 x i8] c"IEND\00", align 1
@.const.png_sig = private unnamed_addr constant [8 x i8] c"\89PNG\0D\0A\1A\0A", align 1
@.const.len_base = private unnamed_addr constant [29 x i16] [i16 3, i16 4, i16 5, i16 6, i16 7, i16 8, i16 9, i16 10, i16 11, i16 13, i16 15, i16 17, i16 19, i16 23, i16 27, i16 31, i16 35, i16 43, i16 51, i16 59, i16 67, i16 83, i16 99, i16 115, i16 131, i16 163, i16 195, i16 227, i16 258], align 2
@.const.len_ext = private unnamed_addr constant [29 x i8] [i8 0, i8 0, i8 0, i8 0, i8 0, i8 0, i8 0, i8 0, i8 1, i8 1, i8 1, i8 1, i8 2, i8 2, i8 2, i8 2, i8 3, i8 3, i8 3, i8 3, i8 4, i8 4, i8 4, i8 4, i8 5, i8 5, i8 5, i8 5, i8 0], align 1
@.const.dist_base = private unnamed_addr constant [30 x i16] [i16 1, i16 2, i16 3, i16 4, i16 5, i16 7, i16 9, i16 13, i16 17, i16 25, i16 33, i16 49, i16 65, i16 97, i16 129, i16 193, i16 257, i16 385, i16 513, i16 769, i16 1025, i16 1537, i16 2049, i16 3073, i16 4097, i16 6145, i16 8193, i16 12289, i16 16385, i16 24577], align 2
@.const.dist_ext = private unnamed_addr constant [30 x i8] [i8 0, i8 0, i8 0, i8 0, i8 1, i8 1, i8 2, i8 2, i8 3, i8 3, i8 4, i8 4, i8 5, i8 5, i8 6, i8 6, i8 7, i8 7, i8 8, i8 8, i8 9, i8 9, i8 10, i8 10, i8 11, i8 11, i8 12, i8 12, i8 13, i8 13], align 1
@.const.cl_order = private unnamed_addr constant [19 x i8] [i8 16, i8 17, i8 18, i8 0, i8 8, i8 7, i8 9, i8 6, i8 10, i8 5, i8 11, i8 4, i8 12, i8 3, i8 13, i8 2, i8 14, i8 1, i8 15], align 1
%rts_br_t = type { ptr, i64, i64, i32, i32 }
%rts_huff_t = type { [16 x i16], [288 x i16] }

define internal i1 @__rts_fs_exists(ptr %fs, ptr %path) #0 {
entry:
  %is_null = icmp eq ptr %path, null
  br i1 %is_null, label %ret_no, label %chk_nonempty
chk_nonempty:
  %c0 = load i8, ptr %path, align 1
  %is_empty = icmp eq i8 %c0, 0
  br i1 %is_empty, label %ret_no, label %chk_attr
chk_attr:
  %attr = call i32 @GetFileAttributesA(ptr %path)
  %ok = icmp ne i32 %attr, -1
  ret i1 %ok
ret_no:
  ret i1 false
}

define internal i64 @__rts_fs_file_size(ptr %fs, ptr %path) #0 {
entry:
  %is_null = icmp eq ptr %path, null
  br i1 %is_null, label %ret_z, label %open_f
open_f:
  %fp = call ptr @fopen(ptr %path, ptr @.str.hal_rb)
  %fn = icmp eq ptr %fp, null
  br i1 %fn, label %ret_z, label %seek
seek:
  %sk = call i32 @fseek(ptr %fp, i32 0, i32 2)
  %sk_ok = icmp eq i32 %sk, 0
  br i1 %sk_ok, label %tell, label %cls_z
tell:
  %sz32 = call i32 @ftell(ptr %fp)
  %cl0 = call i32 @fclose(ptr %fp)
  %pos = icmp sgt i32 %sz32, 0
  %sz64 = sext i32 %sz32 to i64
  %r = select i1 %pos, i64 %sz64, i64 0
  ret i64 %r
cls_z:
  %cl1 = call i32 @fclose(ptr %fp)
  ret i64 0
ret_z:
  ret i64 0
}

define internal i64 @__rts_fs_read_text(ptr %fs, ptr %path, %rts_slice_t %out) #0 {
entry:
  %dp = extractvalue %rts_slice_t %out, 0
  %ln = extractvalue %rts_slice_t %out, 1
  %r = call i64 @__rts_fs_read_raw(ptr %fs, ptr %path, ptr %dp, i64 %ln)
  %has_room = icmp ult i64 %r, %ln
  br i1 %has_room, label %nul, label %done
nul:
  %zp = getelementptr inbounds i8, ptr %dp, i64 %r
  store i8 0, ptr %zp, align 1
  br label %done
done:
  ret i64 %r
}

define internal i64 @__rts_fs_read_raw_slice(ptr %fs, ptr %path, %rts_slice_t %dst) #0 {
entry:
  %dp = extractvalue %rts_slice_t %dst, 0
  %ln = extractvalue %rts_slice_t %dst, 1
  %r = call i64 @__rts_fs_read_raw(ptr %fs, ptr %path, ptr %dp, i64 %ln)
  ret i64 %r
}

define internal i1 @__rts_fs_write_raw_slice(ptr %fs, ptr %path, %rts_slice_t %src) #0 {
entry:
  %dp = extractvalue %rts_slice_t %src, 0
  %ln = extractvalue %rts_slice_t %src, 1
  %r = call i1 @__rts_fs_write_bytes(ptr %fs, ptr %path, ptr %dp, i64 %ln)
  ret i1 %r
}

define internal i1 @__rts_fs_write_raw_len(ptr %fs, ptr %path, %rts_slice_t %src, i64 %byte_len) #0 {
entry:
  %dp = extractvalue %rts_slice_t %src, 0
  %ln = extractvalue %rts_slice_t %src, 1
  %ov = icmp ugt i64 %byte_len, %ln
  br i1 %ov, label %retf, label %do_w
do_w:
  %r = call i1 @__rts_fs_write_bytes(ptr %fs, ptr %path, ptr %dp, i64 %byte_len)
  ret i1 %r
retf:
  ret i1 false
}

define internal i64 @__rts_fs_list_dir(ptr %fs, ptr %path, %rts_slice_t %out) #0 {
entry:
  %dp = extractvalue %rts_slice_t %out, 0
  %ln = extractvalue %rts_slice_t %out, 1
  %pn = icmp eq ptr %path, null
  %dn = icmp eq ptr %dp, null
  %lz = icmp eq i64 %ln, 0
  %b0 = or i1 %pn, %dn
  %bad = or i1 %b0, %lz
  br i1 %bad, label %ret0, label %find_go
find_go:
  %pat = alloca [520 x i8], align 1
  %w = call i32 (ptr, i64, ptr, ...) @snprintf(ptr %pat, i64 520, ptr @.str.hal_star, ptr %path)
  %fd = alloca [320 x i8], align 4
  %h = call ptr @FindFirstFileA(ptr %pat, ptr %fd)
  %inv = inttoptr i64 -1 to ptr
  %h_ok = icmp ne ptr %h, %inv
  %pos_p = alloca i64, align 8
  store i64 0, ptr %pos_p, align 8
  br i1 %h_ok, label %loop_body, label %fin
loop_body:
  %fname = getelementptr inbounds i8, ptr %fd, i64 44
  %c_dot = call i32 @strcmp(ptr %fname, ptr @.str.hal_dot)
  %is_dot = icmp eq i32 %c_dot, 0
  %c_dd = call i32 @strcmp(ptr %fname, ptr @.str.hal_dotdot)
  %is_dd = icmp eq i32 %c_dd, 0
  %skip = or i1 %is_dot, %is_dd
  br i1 %skip, label %next_ent, label %add_ent
add_ent:
  %fl = call i64 @strlen(ptr %fname)
  %cur = load i64, ptr %pos_p, align 8
  %need0 = add i64 %cur, %fl
  %need1 = add i64 %need0, 1
  %fits = icmp ult i64 %need1, %ln
  br i1 %fits, label %copy_ent, label %close_h
copy_ent:
  %dst_p = getelementptr inbounds i8, ptr %dp, i64 %cur
  call void @llvm.memcpy.p0.p0.i64(ptr %dst_p, ptr %fname, i64 %fl, i1 false)
  %nl_p = getelementptr inbounds i8, ptr %dp, i64 %need0
  store i8 10, ptr %nl_p, align 1
  store i64 %need1, ptr %pos_p, align 8
  br label %next_ent
next_ent:
  %has_next = call i32 @FindNextFileA(ptr %h, ptr %fd)
  %nxt_b = icmp ne i32 %has_next, 0
  br i1 %nxt_b, label %loop_body, label %close_h
close_h:
  %fc = call i32 @FindClose(ptr %h)
  br label %fin
fin:
  %fpos = load i64, ptr %pos_p, align 8
  %has_z = icmp ult i64 %fpos, %ln
  br i1 %has_z, label %write_z, label %ret_pos
write_z:
  %zp = getelementptr inbounds i8, ptr %dp, i64 %fpos
  store i8 0, ptr %zp, align 1
  br label %ret_pos
ret_pos:
  ret i64 %fpos
ret0:
  ret i64 0
}

define internal ptr @__rts_hal_slurp_file(ptr %path, i64 %max_sz, ptr %out_sz) #0 {
entry:
  %pn = icmp eq ptr %path, null
  br i1 %pn, label %fail, label %open_f
open_f:
  %fp = call ptr @fopen(ptr %path, ptr @.str.hal_rb)
  %fn = icmp eq ptr %fp, null
  br i1 %fn, label %fail, label %sz_chk
sz_chk:
  %sk = call i32 @fseek(ptr %fp, i32 0, i32 2)
  %sk_bad = icmp ne i32 %sk, 0
  br i1 %sk_bad, label %cls_fail, label %do_tell
do_tell:
  %sz32 = call i32 @ftell(ptr %fp)
  %sz64 = sext i32 %sz32 to i64
  %le0 = icmp sle i64 %sz64, 0
  %gt_m = icmp ugt i64 %sz64, %max_sz
  %bad_sz = or i1 %le0, %gt_m
  br i1 %bad_sz, label %cls_fail, label %rewind
rewind:
  %sk2 = call i32 @fseek(ptr %fp, i32 0, i32 0)
  %buf = call ptr @calloc(i64 %sz64, i64 1)
  %bn = icmp eq ptr %buf, null
  br i1 %bn, label %cls_fail, label %rd
rd:
  %got = call i64 @fread(ptr %buf, i64 1, i64 %sz64, ptr %fp)
  %cl0 = call i32 @fclose(ptr %fp)
  %ok = icmp eq i64 %got, %sz64
  br i1 %ok, label %ret_ok, label %free_fail
ret_ok:
  store i64 %sz64, ptr %out_sz, align 8
  ret ptr %buf
free_fail:
  call void @free(ptr %buf)
  ret ptr null
cls_fail:
  %cl1 = call i32 @fclose(ptr %fp)
  br label %fail
fail:
  store i64 0, ptr %out_sz, align 8
  ret ptr null
}

define internal i32 @__rts_br_bits(ptr %br, i32 %n) #0 {
entry:
  %src_p = getelementptr inbounds %rts_br_t, ptr %br, i32 0, i32 0
  %len_p = getelementptr inbounds %rts_br_t, ptr %br, i32 0, i32 1
  %pos_p = getelementptr inbounds %rts_br_t, ptr %br, i32 0, i32 2
  %bb_p  = getelementptr inbounds %rts_br_t, ptr %br, i32 0, i32 3
  %bc_p  = getelementptr inbounds %rts_br_t, ptr %br, i32 0, i32 4
  br label %cond
cond:
  %bc = load i32, ptr %bc_p, align 4
  %need = icmp slt i32 %bc, %n
  br i1 %need, label %fill, label %ext
fill:
  %pos = load i64, ptr %pos_p, align 8
  %len = load i64, ptr %len_p, align 8
  %ok = icmp ult i64 %pos, %len
  br i1 %ok, label %rd_b, label %after_rd
rd_b:
  %src = load ptr, ptr %src_p, align 8
  %bp = getelementptr inbounds i8, ptr %src, i64 %pos
  %b8 = load i8, ptr %bp, align 1
  %b32 = zext i8 %b8 to i32
  %pos_n = add i64 %pos, 1
  store i64 %pos_n, ptr %pos_p, align 8
  br label %after_rd
after_rd:
  %bv = phi i32 [ %b32, %rd_b ], [ 0, %fill ]
  %sh = shl i32 %bv, %bc
  %bb = load i32, ptr %bb_p, align 4
  %bb2 = or i32 %bb, %sh
  store i32 %bb2, ptr %bb_p, align 4
  %bc2 = add i32 %bc, 8
  store i32 %bc2, ptr %bc_p, align 4
  br label %cond
ext:
  %bbe = load i32, ptr %bb_p, align 4
  %sh1 = shl i32 1, %n
  %mask = sub i32 %sh1, 1
  %res = and i32 %bbe, %mask
  %bbn = lshr i32 %bbe, %n
  store i32 %bbn, ptr %bb_p, align 4
  %bcn = sub i32 %bc, %n
  store i32 %bcn, ptr %bc_p, align 4
  ret i32 %res
}

define internal void @__rts_huff_build(ptr %t, ptr %lens, i32 %n) #0 {
entry:
  call void @llvm.memset.p0.i64(ptr %t, i8 0, i64 608, i1 false)
  %offs = alloca [16 x i16], align 2
  call void @llvm.memset.p0.i64(ptr %offs, i8 0, i64 32, i1 false)
  %cnt_arr = getelementptr inbounds %rts_huff_t, ptr %t, i32 0, i32 0
  %sym_arr = getelementptr inbounds %rts_huff_t, ptr %t, i32 0, i32 1
  %ip = alloca i32, align 4
  store i32 0, ptr %ip, align 4
  br label %c_cond
c_cond:
  %i0 = load i32, ptr %ip, align 4
  %ok0 = icmp slt i32 %i0, %n
  br i1 %ok0, label %c_body, label %o_init
c_body:
  %i64_0 = sext i32 %i0 to i64
  %lp0 = getelementptr inbounds i8, ptr %lens, i64 %i64_0
  %l8 = load i8, ptr %lp0, align 1
  %l32 = zext i8 %l8 to i32
  %gt0 = icmp sgt i32 %l32, 0
  %lt16 = icmp slt i32 %l32, 16
  %v0 = and i1 %gt0, %lt16
  br i1 %v0, label %c_inc, label %c_next
c_inc:
  %l64_0 = zext i32 %l32 to i64
  %cp0 = getelementptr inbounds [16 x i16], ptr %cnt_arr, i64 0, i64 %l64_0
  %cv0 = load i16, ptr %cp0, align 2
  %cv1 = add i16 %cv0, 1
  store i16 %cv1, ptr %cp0, align 2
  br label %c_next
c_next:
  %in0 = add i32 %i0, 1
  store i32 %in0, ptr %ip, align 4
  br label %c_cond
o_init:
  %left_p = alloca i16, align 2
  store i16 0, ptr %left_p, align 2
  store i32 1, ptr %ip, align 4
  br label %o_cond
o_cond:
  %len1 = load i32, ptr %ip, align 4
  %ok1 = icmp slt i32 %len1, 16
  br i1 %ok1, label %o_body, label %s_init
o_body:
  %len64 = sext i32 %len1 to i64
  %op1 = getelementptr inbounds [16 x i16], ptr %offs, i64 0, i64 %len64
  %lv = load i16, ptr %left_p, align 2
  store i16 %lv, ptr %op1, align 2
  %cp1 = getelementptr inbounds [16 x i16], ptr %cnt_arr, i64 0, i64 %len64
  %cv2 = load i16, ptr %cp1, align 2
  %lv2 = add i16 %lv, %cv2
  store i16 %lv2, ptr %left_p, align 2
  %len_n = add i32 %len1, 1
  store i32 %len_n, ptr %ip, align 4
  br label %o_cond
s_init:
  store i32 0, ptr %ip, align 4
  br label %s_cond
s_cond:
  %i2 = load i32, ptr %ip, align 4
  %ok2 = icmp slt i32 %i2, %n
  br i1 %ok2, label %s_body, label %done
s_body:
  %i64_2 = sext i32 %i2 to i64
  %lp2 = getelementptr inbounds i8, ptr %lens, i64 %i64_2
  %l8_2 = load i8, ptr %lp2, align 1
  %l32_2 = zext i8 %l8_2 to i32
  %gt0_2 = icmp sgt i32 %l32_2, 0
  %lt16_2 = icmp slt i32 %l32_2, 16
  %v2 = and i1 %gt0_2, %lt16_2
  br i1 %v2, label %s_put, label %s_next
s_put:
  %l64_2 = zext i32 %l32_2 to i64
  %op2 = getelementptr inbounds [16 x i16], ptr %offs, i64 0, i64 %l64_2
  %ov = load i16, ptr %op2, align 2
  %ov1 = add i16 %ov, 1
  store i16 %ov1, ptr %op2, align 2
  %ov64 = zext i16 %ov to i64
  %sp2 = getelementptr inbounds [288 x i16], ptr %sym_arr, i64 0, i64 %ov64
  %sym16 = trunc i32 %i2 to i16
  store i16 %sym16, ptr %sp2, align 2
  br label %s_next
s_next:
  %in2 = add i32 %i2, 1
  store i32 %in2, ptr %ip, align 4
  br label %s_cond
done:
  ret void
}

define internal i32 @__rts_huff_decode(ptr %br, ptr %t) #0 {
entry:
  %cnt_arr = getelementptr inbounds %rts_huff_t, ptr %t, i32 0, i32 0
  %sym_arr = getelementptr inbounds %rts_huff_t, ptr %t, i32 0, i32 1
  %code_p = alloca i32, align 4
  %first_p = alloca i32, align 4
  %index_p = alloca i32, align 4
  %len_p = alloca i32, align 4
  store i32 0, ptr %code_p, align 4
  store i32 0, ptr %first_p, align 4
  store i32 0, ptr %index_p, align 4
  store i32 1, ptr %len_p, align 4
  br label %cond
cond:
  %len = load i32, ptr %len_p, align 4
  %ok = icmp slt i32 %len, 16
  br i1 %ok, label %body, label %fail
body:
  %bit = call i32 @__rts_br_bits(ptr %br, i32 1)
  %c0 = load i32, ptr %code_p, align 4
  %c1 = or i32 %c0, %bit
  %l64 = sext i32 %len to i64
  %cp = getelementptr inbounds [16 x i16], ptr %cnt_arr, i64 0, i64 %l64
  %cnt16 = load i16, ptr %cp, align 2
  %cnt = zext i16 %cnt16 to i32
  %first = load i32, ptr %first_p, align 4
  %index = load i32, ptr %index_p, align 4
  %diff = sub i32 %c1, %cnt
  %hit = icmp slt i32 %diff, %first
  br i1 %hit, label %found, label %step
found:
  %off0 = sub i32 %c1, %first
  %off1 = add i32 %index, %off0
  %off64 = sext i32 %off1 to i64
  %sp = getelementptr inbounds [288 x i16], ptr %sym_arr, i64 0, i64 %off64
  %sym16 = load i16, ptr %sp, align 2
  %sym = zext i16 %sym16 to i32
  ret i32 %sym
step:
  %idx_n = add i32 %index, %cnt
  %fst_n = add i32 %first, %cnt
  %fst_sh = shl i32 %fst_n, 1
  %c_sh = shl i32 %c1, 1
  store i32 %idx_n, ptr %index_p, align 4
  store i32 %fst_sh, ptr %first_p, align 4
  store i32 %c_sh, ptr %code_p, align 4
  %ln_n = add i32 %len, 1
  store i32 %ln_n, ptr %len_p, align 4
  br label %cond
fail:
  ret i32 -1
}

define internal i1 @__rts_inflate_zlib(ptr %src, i64 %src_len, ptr %dst, i64 %dst_cap, ptr %out_len) #0 {
entry:
  %too_sm = icmp ult i64 %src_len, 6
  br i1 %too_sm, label %fail, label %init
init:
  %br = alloca %rts_br_t, align 8
  %br0 = getelementptr inbounds %rts_br_t, ptr %br, i32 0, i32 0
  %br1 = getelementptr inbounds %rts_br_t, ptr %br, i32 0, i32 1
  %br2 = getelementptr inbounds %rts_br_t, ptr %br, i32 0, i32 2
  %br3 = getelementptr inbounds %rts_br_t, ptr %br, i32 0, i32 3
  %br4 = getelementptr inbounds %rts_br_t, ptr %br, i32 0, i32 4
  %src_p2 = getelementptr inbounds i8, ptr %src, i64 2
  %len_m2 = sub i64 %src_len, 2
  store ptr %src_p2, ptr %br0, align 8
  store i64 %len_m2, ptr %br1, align 8
  store i64 0, ptr %br2, align 8
  store i32 0, ptr %br3, align 4
  store i32 0, ptr %br4, align 4
  %op_p = alloca i64, align 8
  store i64 0, ptr %op_p, align 8
  %lit_t = alloca %rts_huff_t, align 2
  %dist_t = alloca %rts_huff_t, align 2
  %cl_t = alloca %rts_huff_t, align 2
  %b1_ll = alloca [288 x i8], align 1
  %b1_dl = alloca [32 x i8], align 1
  %b1_i = alloca i32, align 4
  %cl_lens = alloca [19 x i8], align 1
  %cl_i = alloca i32, align 4
  %all_lens = alloca [320 x i8], align 1
  %idx_p = alloca i32, align 4
  %rp_cnt = alloca i32, align 4
  br label %blk_loop
blk_loop:
  %bfinal = call i32 @__rts_br_bits(ptr %br, i32 1)
  %btype = call i32 @__rts_br_bits(ptr %br, i32 2)
  %is_b0 = icmp eq i32 %btype, 0
  br i1 %is_b0, label %do_b0, label %chk_b12
do_b0:
  store i32 0, ptr %br3, align 4
  store i32 0, ptr %br4, align 4
  %b0_pos = load i64, ptr %br2, align 8
  %b0_need = add i64 %b0_pos, 4
  %b0_oob = icmp ugt i64 %b0_need, %len_m2
  br i1 %b0_oob, label %fail, label %b0_hdr
b0_hdr:
  %lo_p = getelementptr inbounds i8, ptr %src_p2, i64 %b0_pos
  %hi_idx = add i64 %b0_pos, 1
  %hi_p = getelementptr inbounds i8, ptr %src_p2, i64 %hi_idx
  %lo8 = load i8, ptr %lo_p, align 1
  %hi8 = load i8, ptr %hi_p, align 1
  %lo64 = zext i8 %lo8 to i64
  %hi64 = zext i8 %hi8 to i64
  %hi_sh = shl i64 %hi64, 8
  %blen = or i64 %lo64, %hi_sh
  store i64 %b0_need, ptr %br2, align 8
  %b0_end = add i64 %b0_need, %blen
  %b0_op = load i64, ptr %op_p, align 8
  %b0_on = add i64 %b0_op, %blen
  %bad_s = icmp ugt i64 %b0_end, %len_m2
  %bad_d = icmp ugt i64 %b0_on, %dst_cap
  %b0_bad = or i1 %bad_s, %bad_d
  br i1 %b0_bad, label %fail, label %b0_cp
b0_cp:
  %b0_src = getelementptr inbounds i8, ptr %src_p2, i64 %b0_need
  %b0_dst = getelementptr inbounds i8, ptr %dst, i64 %b0_op
  call void @llvm.memcpy.p0.p0.i64(ptr %b0_dst, ptr %b0_src, i64 %blen, i1 false)
  store i64 %b0_end, ptr %br2, align 8
  store i64 %b0_on, ptr %op_p, align 8
  br label %blk_next
chk_b12:
  %is_b1 = icmp eq i32 %btype, 1
  %is_b2 = icmp eq i32 %btype, 2
  %is_12 = or i1 %is_b1, %is_b2
  br i1 %is_12, label %b12_init, label %fail
b12_init:
  br i1 %is_b1, label %b1_init, label %b2_init
b1_init:
  store i32 0, ptr %b1_i, align 4
  br label %b1_lc
b1_lc:
  %lv_i = load i32, ptr %b1_i, align 4
  %lv_ok = icmp slt i32 %lv_i, 288
  br i1 %lv_ok, label %b1_lb, label %b1_d_init
b1_lb:
  %c_143 = icmp sle i32 %lv_i, 143
  %c_255 = icmp sle i32 %lv_i, 255
  %c_279 = icmp sle i32 %lv_i, 279
  %val_0 = select i1 %c_279, i8 7, i8 8
  %val_1 = select i1 %c_255, i8 9, i8 %val_0
  %val_f = select i1 %c_143, i8 8, i8 %val_1
  %lv64 = sext i32 %lv_i to i64
  %b1_lp = getelementptr inbounds [288 x i8], ptr %b1_ll, i64 0, i64 %lv64
  store i8 %val_f, ptr %b1_lp, align 1
  %lv_in = add i32 %lv_i, 1
  store i32 %lv_in, ptr %b1_i, align 4
  br label %b1_lc
b1_d_init:
  call void @llvm.memset.p0.i64(ptr %b1_dl, i8 5, i64 32, i1 false)
  call void @__rts_huff_build(ptr %lit_t, ptr %b1_ll, i32 288)
  call void @__rts_huff_build(ptr %dist_t, ptr %b1_dl, i32 32)
  br label %lz_loop
b2_init:
  %hlit0 = call i32 @__rts_br_bits(ptr %br, i32 5)
  %hlit = add i32 %hlit0, 257
  %hdist0 = call i32 @__rts_br_bits(ptr %br, i32 5)
  %hdist = add i32 %hdist0, 1
  %hclen0 = call i32 @__rts_br_bits(ptr %br, i32 4)
  %hclen = add i32 %hclen0, 4
  call void @llvm.memset.p0.i64(ptr %cl_lens, i8 0, i64 19, i1 false)
  store i32 0, ptr %cl_i, align 4
  br label %b2_cl_cond
b2_cl_cond:
  %ci = load i32, ptr %cl_i, align 4
  %ci_ok = icmp slt i32 %ci, %hclen
  br i1 %ci_ok, label %b2_cl_body, label %b2_all_init
b2_cl_body:
  %clb = call i32 @__rts_br_bits(ptr %br, i32 3)
  %clb8 = trunc i32 %clb to i8
  %ci64 = sext i32 %ci to i64
  %ord_p = getelementptr inbounds [19 x i8], ptr @.const.cl_order, i64 0, i64 %ci64
  %ord8 = load i8, ptr %ord_p, align 1
  %ord64 = zext i8 %ord8 to i64
  %clp = getelementptr inbounds [19 x i8], ptr %cl_lens, i64 0, i64 %ord64
  store i8 %clb8, ptr %clp, align 1
  %cin = add i32 %ci, 1
  store i32 %cin, ptr %cl_i, align 4
  br label %b2_cl_cond
b2_all_init:
  call void @__rts_huff_build(ptr %cl_t, ptr %cl_lens, i32 19)
  call void @llvm.memset.p0.i64(ptr %all_lens, i8 0, i64 320, i1 false)
  %tot = add i32 %hlit, %hdist
  store i32 0, ptr %idx_p, align 4
  br label %b2_all_cond
b2_all_cond:
  %ai = load i32, ptr %idx_p, align 4
  %ai_ok = icmp slt i32 %ai, %tot
  br i1 %ai_ok, label %b2_all_body, label %b2_build
b2_all_body:
  %asym = call i32 @__rts_huff_decode(ptr %br, ptr %cl_t)
  %asym_neg = icmp slt i32 %asym, 0
  br i1 %asym_neg, label %fail, label %b2_sym_chk
b2_sym_chk:
  %is_lit_l = icmp slt i32 %asym, 16
  br i1 %is_lit_l, label %b2_lit_l, label %b2_rep_chk
b2_lit_l:
  %al8 = trunc i32 %asym to i8
  %ai64 = sext i32 %ai to i64
  %ap0 = getelementptr inbounds [320 x i8], ptr %all_lens, i64 0, i64 %ai64
  store i8 %al8, ptr %ap0, align 1
  %ain = add i32 %ai, 1
  store i32 %ain, ptr %idx_p, align 4
  br label %b2_all_cond
b2_rep_chk:
  %is_16 = icmp eq i32 %asym, 16
  br i1 %is_16, label %b2_r16, label %b2_chk17
b2_r16:
  %has_prev = icmp sgt i32 %ai, 0
  %ai_m1 = sub i32 %ai, 1
  %ai_m1_64 = sext i32 %ai_m1 to i64
  %prev_p2 = getelementptr inbounds [320 x i8], ptr %all_lens, i64 0, i64 %ai_m1_64
  %prev_v = load i8, ptr %prev_p2, align 1
  %val16 = select i1 %has_prev, i8 %prev_v, i8 0
  %eb16 = call i32 @__rts_br_bits(ptr %br, i32 2)
  %rep16 = add i32 %eb16, 3
  br label %b2_rep_go
b2_chk17:
  %is_17 = icmp eq i32 %asym, 17
  br i1 %is_17, label %b2_r17, label %b2_r18
b2_r17:
  %eb17 = call i32 @__rts_br_bits(ptr %br, i32 3)
  %rep17 = add i32 %eb17, 3
  br label %b2_rep_go
b2_r18:
  %eb18 = call i32 @__rts_br_bits(ptr %br, i32 7)
  %rep18 = add i32 %eb18, 11
  br label %b2_rep_go
b2_rep_go:
  %r_val = phi i8 [ %val16, %b2_r16 ], [ 0, %b2_r17 ], [ 0, %b2_r18 ]
  %r_cnt_init = phi i32 [ %rep16, %b2_r16 ], [ %rep17, %b2_r17 ], [ %rep18, %b2_r18 ]
  store i32 %r_cnt_init, ptr %rp_cnt, align 4
  br label %b2_rep_loop
b2_rep_loop:
  %rc = load i32, ptr %rp_cnt, align 4
  %ri = load i32, ptr %idx_p, align 4
  %r_pos = icmp sgt i32 %rc, 0
  %r_lt = icmp slt i32 %ri, %tot
  %r_go = and i1 %r_pos, %r_lt
  br i1 %r_go, label %b2_rep_step, label %b2_all_cond
b2_rep_step:
  %ri64 = sext i32 %ri to i64
  %ap_r = getelementptr inbounds [320 x i8], ptr %all_lens, i64 0, i64 %ri64
  store i8 %r_val, ptr %ap_r, align 1
  %ri_n = add i32 %ri, 1
  %rc_n = sub i32 %rc, 1
  store i32 %ri_n, ptr %idx_p, align 4
  store i32 %rc_n, ptr %rp_cnt, align 4
  br label %b2_rep_loop
b2_build:
  call void @__rts_huff_build(ptr %lit_t, ptr %all_lens, i32 %hlit)
  %hlit64 = sext i32 %hlit to i64
  %dist_lens_p = getelementptr inbounds [320 x i8], ptr %all_lens, i64 0, i64 %hlit64
  call void @__rts_huff_build(ptr %dist_t, ptr %dist_lens_p, i32 %hdist)
  br label %lz_loop
lz_loop:
  %sym = call i32 @__rts_huff_decode(ptr %br, ptr %lit_t)
  %sym_neg = icmp slt i32 %sym, 0
  br i1 %sym_neg, label %fail, label %lz_disp
lz_disp:
  %is_lit = icmp slt i32 %sym, 256
  br i1 %is_lit, label %lz_lit, label %lz_chk256
lz_lit:
  %cur_op0 = load i64, ptr %op_p, align 8
  %op0_full = icmp uge i64 %cur_op0, %dst_cap
  br i1 %op0_full, label %fail, label %lz_put_lit
lz_put_lit:
  %sym8 = trunc i32 %sym to i8
  %dp0 = getelementptr inbounds i8, ptr %dst, i64 %cur_op0
  store i8 %sym8, ptr %dp0, align 1
  %op0_n = add i64 %cur_op0, 1
  store i64 %op0_n, ptr %op_p, align 8
  br label %lz_loop
lz_chk256:
  %is_eob = icmp eq i32 %sym, 256
  br i1 %is_eob, label %blk_next, label %lz_match
lz_match:
  %li = sub i32 %sym, 257
  %li_lo = icmp slt i32 %li, 0
  %li_hi = icmp sge i32 %li, 29
  %li_bad = or i1 %li_lo, %li_hi
  br i1 %li_bad, label %fail, label %lz_len
lz_len:
  %li64 = sext i32 %li to i64
  %lbp = getelementptr inbounds [29 x i16], ptr @.const.len_base, i64 0, i64 %li64
  %lep = getelementptr inbounds [29 x i8], ptr @.const.len_ext, i64 0, i64 %li64
  %lb16 = load i16, ptr %lbp, align 2
  %le8 = load i8, ptr %lep, align 1
  %lb32 = zext i16 %lb16 to i32
  %le32 = zext i8 %le8 to i32
  %lex = call i32 @__rts_br_bits(ptr %br, i32 %le32)
  %mlen32 = add i32 %lb32, %lex
  %mlen = zext i32 %mlen32 to i64
  %di = call i32 @__rts_huff_decode(ptr %br, ptr %dist_t)
  %di_lo = icmp slt i32 %di, 0
  %di_hi = icmp sge i32 %di, 30
  %di_bad = or i1 %di_lo, %di_hi
  br i1 %di_bad, label %fail, label %lz_dist
lz_dist:
  %di64 = sext i32 %di to i64
  %dbp = getelementptr inbounds [30 x i16], ptr @.const.dist_base, i64 0, i64 %di64
  %dep = getelementptr inbounds [30 x i8], ptr @.const.dist_ext, i64 0, i64 %di64
  %db16 = load i16, ptr %dbp, align 2
  %de8 = load i8, ptr %dep, align 1
  %db32 = zext i16 %db16 to i32
  %de32 = zext i8 %de8 to i32
  %dex = call i32 @__rts_br_bits(ptr %br, i32 %de32)
  %mdist32 = add i32 %db32, %dex
  %mdist = zext i32 %mdist32 to i64
  %cop = load i64, ptr %op_p, align 8
  %d0 = icmp eq i64 %mdist, 0
  %d_oob = icmp ugt i64 %mdist, %cop
  %end_cp = add i64 %cop, %mlen
  %c_oob = icmp ugt i64 %end_cp, %dst_cap
  %b_m0 = or i1 %d0, %d_oob
  %b_m = or i1 %b_m0, %c_oob
  br i1 %b_m, label %fail, label %lz_cp_init
lz_cp_init:
  %kp = alloca i64, align 8
  store i64 0, ptr %kp, align 8
  br label %lz_cp_cond
lz_cp_cond:
  %kv = load i64, ptr %kp, align 8
  %k_more = icmp ult i64 %kv, %mlen
  br i1 %k_more, label %lz_cp_body, label %lz_loop
lz_cp_body:
  %cur_o = load i64, ptr %op_p, align 8
  %src_o = sub i64 %cur_o, %mdist
  %sp_m = getelementptr inbounds i8, ptr %dst, i64 %src_o
  %dp_m = getelementptr inbounds i8, ptr %dst, i64 %cur_o
  %byte_m = load i8, ptr %sp_m, align 1
  store i8 %byte_m, ptr %dp_m, align 1
  %cur_on = add i64 %cur_o, 1
  %kv_n = add i64 %kv, 1
  store i64 %cur_on, ptr %op_p, align 8
  store i64 %kv_n, ptr %kp, align 8
  br label %lz_cp_cond
blk_next:
  %more_b = icmp eq i32 %bfinal, 0
  br i1 %more_b, label %blk_loop, label %ok_ret
ok_ret:
  %fin_op = load i64, ptr %op_p, align 8
  store i64 %fin_op, ptr %out_len, align 8
  ret i1 true
fail:
  ret i1 false
}

define internal i8 @__rts_paeth(i8 %a8, i8 %b8, i8 %c8) #0 {
entry:
  %a = zext i8 %a8 to i32
  %b = zext i8 %b8 to i32
  %c = zext i8 %c8 to i32
  %ab = add i32 %a, %b
  %p = sub i32 %ab, %c
  %da0 = sub i32 %p, %a
  %da1 = sub i32 %a, %p
  %ca = icmp sgt i32 %p, %a
  %pa = select i1 %ca, i32 %da0, i32 %da1
  %db0 = sub i32 %p, %b
  %db1 = sub i32 %b, %p
  %cb = icmp sgt i32 %p, %b
  %pb = select i1 %cb, i32 %db0, i32 %db1
  %dc0 = sub i32 %p, %c
  %dc1 = sub i32 %c, %p
  %cc = icmp sgt i32 %p, %c
  %pc = select i1 %cc, i32 %dc0, i32 %dc1
  %le_ab = icmp sle i32 %pa, %pb
  %le_ac = icmp sle i32 %pa, %pc
  %pick_a = and i1 %le_ab, %le_ac
  br i1 %pick_a, label %ret_a, label %chk_bc
ret_a:
  ret i8 %a8
chk_bc:
  %le_bc = icmp sle i32 %pb, %pc
  %r = select i1 %le_bc, i8 %b8, i8 %c8
  ret i8 %r
}

define internal i32 @__rts_be32(ptr %p) #0 {
entry:
  %p0 = getelementptr inbounds i8, ptr %p, i64 0
  %p1 = getelementptr inbounds i8, ptr %p, i64 1
  %p2 = getelementptr inbounds i8, ptr %p, i64 2
  %p3 = getelementptr inbounds i8, ptr %p, i64 3
  %b0 = load i8, ptr %p0, align 1
  %b1 = load i8, ptr %p1, align 1
  %b2 = load i8, ptr %p2, align 1
  %b3 = load i8, ptr %p3, align 1
  %u0 = zext i8 %b0 to i32
  %u1 = zext i8 %b1 to i32
  %u2 = zext i8 %b2 to i32
  %u3 = zext i8 %b3 to i32
  %s0 = shl i32 %u0, 24
  %s1 = shl i32 %u1, 16
  %s2 = shl i32 %u2, 8
  %r0 = or i32 %s0, %s1
  %r1 = or i32 %s2, %u3
  %r = or i32 %r0, %r1
  ret i32 %r
}

define internal i1 @__rts_fs_load_image_rgba(ptr %fs, ptr %path, %rts_slice_t %dst, %rts_slice_t %dims) #0 {
entry:
  %dst_ptr = extractvalue %rts_slice_t %dst, 0
  %dst_len = extractvalue %rts_slice_t %dst, 1
  %pn = icmp eq ptr %path, null
  %dn = icmp eq ptr %dst_ptr, null
  %dz = icmp eq i64 %dst_len, 0
  %b0 = or i1 %pn, %dn
  %bad0 = or i1 %b0, %dz
  br i1 %bad0, label %ret_false, label %slurp
slurp:
  %fsz_p = alloca i64, align 8
  %raw = call ptr @__rts_hal_slurp_file(ptr %path, i64 67108864, ptr %fsz_p)
  %fsz = load i64, ptr %fsz_p, align 8
  %no_raw = icmp eq ptr %raw, null
  %too_sm = icmp ult i64 %fsz, 33
  %bad1 = or i1 %no_raw, %too_sm
  br i1 %bad1, label %free_raw_fail, label %chk_sig
chk_sig:
  %sig_c = call i32 @memcmp(ptr %raw, ptr @.const.png_sig, i64 8)
  %sig_ok = icmp eq i32 %sig_c, 0
  br i1 %sig_ok, label %parse_init, label %free_raw_fail
parse_init:
  %idat = call ptr @calloc(i64 %fsz, i64 1)
  %no_id = icmp eq ptr %idat, null
  br i1 %no_id, label %free_raw_fail, label %chunks_init
chunks_init:
  %w_p = alloca i32, align 4
  %h_p = alloca i32, align 4
  %bd_p = alloca i8, align 1
  %ct_p = alloca i8, align 1
  %id_len_p = alloca i64, align 8
  %pos_p = alloca i64, align 8
  store i32 0, ptr %w_p, align 4
  store i32 0, ptr %h_p, align 4
  store i8 0, ptr %bd_p, align 1
  store i8 0, ptr %ct_p, align 1
  store i64 0, ptr %id_len_p, align 8
  store i64 8, ptr %pos_p, align 8
  br label %chunk_cond
chunk_cond:
  %pos = load i64, ptr %pos_p, align 8
  %end_h = add i64 %pos, 12
  %h_ok = icmp ule i64 %end_h, %fsz
  br i1 %h_ok, label %chunk_rd, label %after_chunks
chunk_rd:
  %cp = getelementptr inbounds i8, ptr %raw, i64 %pos
  %clen32 = call i32 @__rts_be32(ptr %cp)
  %clen = zext i32 %clen32 to i64
  %nxt_pos = add i64 %end_h, %clen
  %c_oob = icmp ugt i64 %nxt_pos, %fsz
  br i1 %c_oob, label %after_chunks, label %chunk_disp
chunk_disp:
  %ctype = getelementptr inbounds i8, ptr %cp, i64 4
  %cdata = getelementptr inbounds i8, ptr %cp, i64 8
  %c_ih = call i32 @memcmp(ptr %ctype, ptr @.str.hal_ihdr, i64 4)
  %is_ih = icmp eq i32 %c_ih, 0
  %ge13 = icmp uge i64 %clen, 13
  %do_ih = and i1 %is_ih, %ge13
  br i1 %do_ih, label %on_ihdr, label %chk_idat
on_ihdr:
  %iw = call i32 @__rts_be32(ptr %cdata)
  %ih_p = getelementptr inbounds i8, ptr %cdata, i64 4
  %ih = call i32 @__rts_be32(ptr %ih_p)
  %bd_src = getelementptr inbounds i8, ptr %cdata, i64 8
  %ct_src = getelementptr inbounds i8, ptr %cdata, i64 9
  %bdv = load i8, ptr %bd_src, align 1
  %ctv = load i8, ptr %ct_src, align 1
  store i32 %iw, ptr %w_p, align 4
  store i32 %ih, ptr %h_p, align 4
  store i8 %bdv, ptr %bd_p, align 1
  store i8 %ctv, ptr %ct_p, align 1
  br label %chunk_next
chk_idat:
  %c_id = call i32 @memcmp(ptr %ctype, ptr @.str.hal_idat, i64 4)
  %is_id = icmp eq i32 %c_id, 0
  br i1 %is_id, label %on_idat, label %chk_iend
on_idat:
  %id_l = load i64, ptr %id_len_p, align 8
  %id_dst = getelementptr inbounds i8, ptr %idat, i64 %id_l
  call void @llvm.memcpy.p0.p0.i64(ptr %id_dst, ptr %cdata, i64 %clen, i1 false)
  %id_ln = add i64 %id_l, %clen
  store i64 %id_ln, ptr %id_len_p, align 8
  br label %chunk_next
chk_iend:
  %c_ie = call i32 @memcmp(ptr %ctype, ptr @.str.hal_iend, i64 4)
  %is_ie = icmp eq i32 %c_ie, 0
  br i1 %is_ie, label %after_chunks, label %chunk_next
chunk_next:
  store i64 %nxt_pos, ptr %pos_p, align 8
  br label %chunk_cond
after_chunks:
  call void @free(ptr %raw)
  %pw = load i32, ptr %w_p, align 4
  %ph = load i32, ptr %h_p, align 4
  %pbd = load i8, ptr %bd_p, align 1
  %pct = load i8, ptr %ct_p, align 1
  %pid = load i64, ptr %id_len_p, align 8
  %is_c6 = icmp eq i8 %pct, 6
  %is_c2 = icmp eq i8 %pct, 2
  %is_c4 = icmp eq i8 %pct, 4
  %is_c0 = icmp eq i8 %pct, 0
  %bpp0 = select i1 %is_c0, i32 1, i32 0
  %bpp1 = select i1 %is_c4, i32 2, i32 %bpp0
  %bpp2 = select i1 %is_c2, i32 3, i32 %bpp1
  %bpp = select i1 %is_c6, i32 4, i32 %bpp2
  %vz0 = icmp eq i32 %pw, 0
  %vz1 = icmp eq i32 %ph, 0
  %vh0 = icmp ugt i32 %pw, 4096
  %vh1 = icmp ugt i32 %ph, 4096
  %vbd = icmp ne i8 %pbd, 8
  %vbpp = icmp eq i32 %bpp, 0
  %vid = icmp eq i64 %pid, 0
  %e0 = or i1 %vz0, %vz1
  %e1 = or i1 %vh0, %vh1
  %e2 = or i1 %vbd, %vbpp
  %e01 = or i1 %e0, %e1
  %e23 = or i1 %e2, %vid
  %meta_bad = or i1 %e01, %e23
  br i1 %meta_bad, label %free_id_fail, label %do_inf
do_inf:
  %pw64 = zext i32 %pw to i64
  %ph64 = zext i32 %ph to i64
  %bpp64 = zext i32 %bpp to i64
  %stride = mul i64 %pw64, %bpp64
  %row_sz = add i64 %stride, 1
  %raw_cap = mul i64 %row_sz, %ph64
  %raw_img = call ptr @calloc(i64 %raw_cap, i64 1)
  %no_ri = icmp eq ptr %raw_img, null
  br i1 %no_ri, label %free_id_fail, label %inf_call
inf_call:
  %inf_out_p = alloca i64, align 8
  store i64 0, ptr %inf_out_p, align 8
  %inf_ok = call i1 @__rts_inflate_zlib(ptr %idat, i64 %pid, ptr %raw_img, i64 %raw_cap, ptr %inf_out_p)
  call void @free(ptr %idat)
  %inf_out = load i64, ptr %inf_out_p, align 8
  %len_ok = icmp uge i64 %inf_out, %raw_cap
  %all_ok = and i1 %inf_ok, %len_ok
  br i1 %all_ok, label %unfilt_init, label %free_ri_fail
unfilt_init:
  %yp = alloca i32, align 4
  store i32 0, ptr %yp, align 4
  %ip = alloca i64, align 8
  %xp = alloca i32, align 4
  %tot_px = mul i64 %pw64, %ph64
  %lt_tot = icmp ult i64 %tot_px, %dst_len
  %copy_cnt = select i1 %lt_tot, i64 %tot_px, i64 %dst_len
  br label %y_cond
y_cond:
  %y = load i32, ptr %yp, align 4
  %y_ok = icmp ult i32 %y, %ph
  br i1 %y_ok, label %y_body, label %upd_dims
y_body:
  %y64 = zext i32 %y to i64
  %y_off = mul i64 %y64, %row_sz
  %ft_p = getelementptr inbounds i8, ptr %raw_img, i64 %y_off
  %ftype = load i8, ptr %ft_p, align 1
  %row_base = add i64 %y_off, 1
  %row = getelementptr inbounds i8, ptr %raw_img, i64 %row_base
  %has_prev = icmp ugt i32 %y, 0
  %ym1 = sub i64 %y64, 1
  %pm_off = mul i64 %ym1, %row_sz
  %pm_base = add i64 %pm_off, 1
  %prev_row = getelementptr inbounds i8, ptr %raw_img, i64 %pm_base
  store i64 0, ptr %ip, align 8
  br label %f_cond
f_cond:
  %ii = load i64, ptr %ip, align 8
  %i_ok = icmp ult i64 %ii, %stride
  br i1 %i_ok, label %f_body, label %px_init
f_body:
  %has_a = icmp uge i64 %ii, %bpp64
  %im_b = sub i64 %ii, %bpp64
  br i1 %has_a, label %ld_a, label %no_a
ld_a:
  %ap_l = getelementptr inbounds i8, ptr %row, i64 %im_b
  %a_v = load i8, ptr %ap_l, align 1
  br label %got_a
no_a:
  br label %got_a
got_a:
  %av = phi i8 [ %a_v, %ld_a ], [ 0, %no_a ]
  br i1 %has_prev, label %ld_b, label %no_b
ld_b:
  %bp_l = getelementptr inbounds i8, ptr %prev_row, i64 %ii
  %b_v = load i8, ptr %bp_l, align 1
  br i1 %has_a, label %ld_c, label %no_c
ld_c:
  %cp_l = getelementptr inbounds i8, ptr %prev_row, i64 %im_b
  %c_v = load i8, ptr %cp_l, align 1
  br label %got_bc
no_c:
  br label %got_bc
no_b:
  br label %got_bc
got_bc:
  %bv = phi i8 [ %b_v, %ld_c ], [ %b_v, %no_c ], [ 0, %no_b ]
  %cv = phi i8 [ %c_v, %ld_c ], [ 0, %no_c ], [ 0, %no_b ]
  %cur_rp = getelementptr inbounds i8, ptr %row, i64 %ii
  %cur_rv = load i8, ptr %cur_rp, align 1
  %is_f1 = icmp eq i8 %ftype, 1
  %is_f2 = icmp eq i8 %ftype, 2
  %is_f3 = icmp eq i8 %ftype, 3
  %is_f4 = icmp eq i8 %ftype, 4
  %av16 = zext i8 %av to i16
  %bv16 = zext i8 %bv to i16
  %ab16 = add i16 %av16, %bv16
  %avg16 = lshr i16 %ab16, 1
  %avg8 = trunc i16 %avg16 to i8
  %pth = call i8 @__rts_paeth(i8 %av, i8 %bv, i8 %cv)
  %d_0 = select i1 %is_f4, i8 %pth, i8 0
  %d_1 = select i1 %is_f3, i8 %avg8, i8 %d_0
  %d_2 = select i1 %is_f2, i8 %bv, i8 %d_1
  %d_3 = select i1 %is_f1, i8 %av, i8 %d_2
  %new_rv = add i8 %cur_rv, %d_3
  store i8 %new_rv, ptr %cur_rp, align 1
  %iin = add i64 %ii, 1
  store i64 %iin, ptr %ip, align 8
  br label %f_cond
px_init:
  store i32 0, ptr %xp, align 4
  br label %x_cond
x_cond:
  %x = load i32, ptr %xp, align 4
  %x_ok = icmp ult i32 %x, %pw
  br i1 %x_ok, label %x_body, label %y_next
x_body:
  %x64 = zext i32 %x to i64
  %row_off_y = mul i64 %y64, %pw64
  %px_idx = add i64 %row_off_y, %x64
  %in_dst = icmp ult i64 %px_idx, %copy_cnt
  br i1 %in_dst, label %pack_px, label %x_next
pack_px:
  %so = mul i64 %x64, %bpp64
  %sp0 = getelementptr inbounds i8, ptr %row, i64 %so
  %s0 = load i8, ptr %sp0, align 1
  %gt1 = icmp ugt i32 %bpp, 1
  br i1 %gt1, label %ld_s1, label %got_s1
ld_s1:
  %sp1 = getelementptr inbounds i8, ptr %sp0, i64 1
  %sv1 = load i8, ptr %sp1, align 1
  br label %got_s1
got_s1:
  %s1 = phi i8 [ %sv1, %ld_s1 ], [ 0, %pack_px ]
  %ge3 = icmp uge i32 %bpp, 3
  br i1 %ge3, label %ld_s2, label %got_s2
ld_s2:
  %sp2 = getelementptr inbounds i8, ptr %sp0, i64 2
  %sv2 = load i8, ptr %sp2, align 1
  br label %got_s2
got_s2:
  %s2 = phi i8 [ %sv2, %ld_s2 ], [ 0, %got_s1 ]
  %is4b = icmp eq i32 %bpp, 4
  br i1 %is4b, label %ld_s3, label %got_s3
ld_s3:
  %sp3 = getelementptr inbounds i8, ptr %sp0, i64 3
  %sv3 = load i8, ptr %sp3, align 1
  br label %got_s3
got_s3:
  %s3 = phi i8 [ %sv3, %ld_s3 ], [ -1, %got_s2 ]
  %is_b4 = icmp eq i32 %bpp, 4
  %is_b3 = icmp eq i32 %bpp, 3
  %is_b2 = icmp eq i32 %bpp, 2
  %rr8 = select i1 %is_b4, i8 %s0, i8 %s0
  %gg8 = select i1 %ge3, i8 %s1, i8 %s0
  %bb8 = select i1 %ge3, i8 %s2, i8 %s0
  %aa8_0 = select i1 %is_b2, i8 %s1, i8 -1
  %aa8 = select i1 %is_b4, i8 %s3, i8 %aa8_0
  %rr = zext i8 %rr8 to i32
  %gg = zext i8 %gg8 to i32
  %bb = zext i8 %bb8 to i32
  %aa = zext i8 %aa8 to i32
  %sa = shl i32 %aa, 24
  %sr = shl i32 %rr, 16
  %sg = shl i32 %gg, 8
  %argb0 = or i32 %sa, %sr
  %argb1 = or i32 %sg, %bb
  %argb = or i32 %argb0, %argb1
  %dp_px = getelementptr inbounds i32, ptr %dst_ptr, i64 %px_idx
  store i32 %argb, ptr %dp_px, align 4
  br label %x_next
x_next:
  %xn = add i32 %x, 1
  store i32 %xn, ptr %xp, align 4
  br label %x_cond
y_next:
  %yn = add i32 %y, 1
  store i32 %yn, ptr %yp, align 4
  br label %y_cond
upd_dims:
  call void @free(ptr %raw_img)
  %dim_ptr = extractvalue %rts_slice_t %dims, 0
  %dim_len = extractvalue %rts_slice_t %dims, 1
  %has_dptr = icmp ne ptr %dim_ptr, null
  %has_d2 = icmp uge i64 %dim_len, 2
  %wr_dims = and i1 %has_dptr, %has_d2
  br i1 %wr_dims, label %store_dims, label %ret_true
store_dims:
  %d0p = getelementptr inbounds i32, ptr %dim_ptr, i64 0
  %d1p = getelementptr inbounds i32, ptr %dim_ptr, i64 1
  store i32 %pw, ptr %d0p, align 4
  store i32 %ph, ptr %d1p, align 4
  br label %ret_true
ret_true:
  ret i1 true
free_ri_fail:
  call void @free(ptr %raw_img)
  ret i1 false
free_id_fail:
  call void @free(ptr %idat)
  ret i1 false
free_raw_fail:
  %has_raw = icmp ne ptr %raw, null
  br i1 %has_raw, label %do_free_raw, label %ret_false
do_free_raw:
  call void @free(ptr %raw)
  br label %ret_false
ret_false:
  ret i1 false
}

define internal i1 @__rts_audio_write_synth_wav(ptr %audio, ptr %path, i32 %sr, i32 %num_samples, i32 %mode) #0 {
entry:
  %p_null = icmp eq ptr %path, null
  %sr0 = icmp eq i32 %sr, 0
  %ns0 = icmp eq i32 %num_samples, 0
  %b0 = or i1 %p_null, %sr0
  %bad = or i1 %b0, %ns0
  br i1 %bad, label %ret_false, label %open_f
open_f:
  %fp = call ptr @fopen(ptr %path, ptr @.str.hal_wb)
  %fn = icmp eq ptr %fp, null
  br i1 %fn, label %ret_false, label %hdr
hdr:
  %dbytes = mul i32 %num_samples, 2
  %rsz = add i32 %dbytes, 36
  %brate = mul i32 %sr, 2
  %i32s = alloca i32, align 4
  %i16s = alloca i16, align 2
  %w0 = call i64 @fwrite(ptr @.str.hal_riff, i64 1, i64 4, ptr %fp)
  store i32 %rsz, ptr %i32s, align 4
  %w1 = call i64 @fwrite(ptr %i32s, i64 4, i64 1, ptr %fp)
  %w2 = call i64 @fwrite(ptr @.str.hal_wavefmt, i64 1, i64 8, ptr %fp)
  store i32 16, ptr %i32s, align 4
  %w3 = call i64 @fwrite(ptr %i32s, i64 4, i64 1, ptr %fp)
  store i16 1, ptr %i16s, align 2
  %w4 = call i64 @fwrite(ptr %i16s, i64 2, i64 1, ptr %fp)
  %w5 = call i64 @fwrite(ptr %i16s, i64 2, i64 1, ptr %fp)
  store i32 %sr, ptr %i32s, align 4
  %w6 = call i64 @fwrite(ptr %i32s, i64 4, i64 1, ptr %fp)
  store i32 %brate, ptr %i32s, align 4
  %w7 = call i64 @fwrite(ptr %i32s, i64 4, i64 1, ptr %fp)
  store i16 2, ptr %i16s, align 2
  %w8 = call i64 @fwrite(ptr %i16s, i64 2, i64 1, ptr %fp)
  store i16 16, ptr %i16s, align 2
  %w9 = call i64 @fwrite(ptr %i16s, i64 2, i64 1, ptr %fp)
  %wa = call i64 @fwrite(ptr @.str.hal_data, i64 1, i64 4, ptr %fp)
  store i32 %dbytes, ptr %i32s, align 4
  %wb = call i64 @fwrite(ptr %i32s, i64 4, i64 1, ptr %fp)
  %sr_f = uitofp i32 %sr to float
  %idx_p = alloca i32, align 4
  store i32 0, ptr %idx_p, align 4
  %rng_p = alloca i32, align 4
  store i32 -1640531527, ptr %rng_p, align 4
  br label %s_cond
s_cond:
  %i = load i32, ptr %idx_p, align 4
  %more = icmp ult i32 %i, %num_samples
  br i1 %more, label %s_body, label %done_wr
s_body:
  %iflt = uitofp i32 %i to float
  %t = fdiv float %iflt, %sr_f
  %is_m1 = icmp eq i32 %mode, 1
  %decay = select i1 %is_m1, float 45.0, float 14.0
  %nt = fsub float 0.0, %t
  %exp_arg = fmul float %nt, %decay
  %env = call float @llvm.exp.f32(float %exp_arg)
  %freq_v = select i1 %is_m1, float 2600.0, float 130.0
  %ph0 = fmul float %t, 0x401921FB60000000
  %ph1 = fmul float %ph0, %freq_v
  %sine = call float @llvm.sin.f32(float %ph1)
  %rng0 = load i32, ptr %rng_p, align 4
  %rng1 = mul i32 %rng0, 1664525
  %rng2 = add i32 %rng1, 1013904223
  store i32 %rng2, ptr %rng_p, align 4
  %rmask = and i32 %rng2, 65535
  %rf0 = uitofp i32 %rmask to float
  %rf1 = fdiv float %rf0, 32768.0
  %noise = fsub float %rf1, 1.0
  %s_m0_a = fmul float %sine, 0x3FE19999A0000000
  %s_m0_b = fmul float %noise, 0x3FDCCCCCC0000000
  %s_m0_ab = fadd float %s_m0_a, %s_m0_b
  %s_m0 = fmul float %s_m0_ab, %env
  %s_m1_a = fmul float %sine, %env
  %s_m1 = fmul float %s_m1_a, 0x3FE4CCCCC0000000
  %s_sel = select i1 %is_m1, float %s_m1, float %s_m0
  %scaled = fmul float %s_sel, 28000.0
  %pcm0 = fptosi float %scaled to i32
  %hi = icmp sgt i32 %pcm0, 32767
  %pcm1 = select i1 %hi, i32 32767, i32 %pcm0
  %lo = icmp slt i32 %pcm1, -32768
  %pcm = select i1 %lo, i32 -32768, i32 %pcm1
  %s16v = trunc i32 %pcm to i16
  store i16 %s16v, ptr %i16s, align 2
  %ws = call i64 @fwrite(ptr %i16s, i64 2, i64 1, ptr %fp)
  %inext = add i32 %i, 1
  store i32 %inext, ptr %idx_p, align 4
  br label %s_cond
done_wr:
  %cl = call i32 @fclose(ptr %fp)
  ret i1 true
ret_false:
  ret i1 false
}

define internal void @__rts_audio_play_wav_async(ptr %audio, ptr %path) #0 {
entry:
  %is_smk = call i1 @__rts_window_is_smoke_test(ptr null)
  br i1 %is_smk, label %done, label %chk_null
chk_null:
  %is_null = icmp eq ptr %path, null
  br i1 %is_null, label %done, label %play
play:
  %r = call i32 @PlaySoundA(ptr %path, ptr null, i32 131075)
  br label %done
done:
  ret void
}

%rts_audio_clip_t = type { ptr, i32, i32 }
%rts_audio_ch_t = type { i32, i32, float, float, float, float, float, i8, i8 }
@__rts_audio_clips = internal global [16 x %rts_audio_clip_t] zeroinitializer, align 8
@__rts_audio_chs = internal global [16 x %rts_audio_ch_t] zeroinitializer, align 8
@__rts_mixer_sr = internal global i32 44100, align 4

define internal i1 @__rts_audio_mixer_init(ptr %audio, i32 %sr) #0 {
entry:
  %pos = icmp ugt i32 %sr, 0
  %use_sr = select i1 %pos, i32 %sr, i32 44100
  store i32 %use_sr, ptr @__rts_mixer_sr, align 4
  call void @llvm.memset.p0.i64(ptr @__rts_audio_chs, i8 0, i64 512, i1 false)
  %f0 = getelementptr inbounds %rts_audio_device_t, ptr %audio, i32 0, i32 0
  %f1 = getelementptr inbounds %rts_audio_device_t, ptr %audio, i32 0, i32 1
  store i32 %use_sr, ptr %f0, align 4
  store i8 1, ptr %f1, align 1
  ret i1 true
}

define internal i1 @__rts_audio_mixer_load_wav(ptr %audio, i32 %slot, ptr %path) #0 {
entry:
  %s_bad = icmp uge i32 %slot, 16
  %pn = icmp eq ptr %path, null
  %b0 = or i1 %s_bad, %pn
  br i1 %b0, label %ret_false, label %slurp
slurp:
  %fsz_p = alloca i64, align 8
  %raw = call ptr @__rts_hal_slurp_file(ptr %path, i64 33554432, ptr %fsz_p)
  %fsz = load i64, ptr %fsz_p, align 8
  %rn = icmp eq ptr %raw, null
  %lt44 = icmp ult i64 %fsz, 44
  %b1 = or i1 %rn, %lt44
  br i1 %b1, label %free_fail, label %chk_hdr
chk_hdr:
  %c_rf = call i32 @memcmp(ptr %raw, ptr @.str.hal_riff, i64 4)
  %p_wv = getelementptr inbounds i8, ptr %raw, i64 8
  %c_wv = call i32 @memcmp(ptr %p_wv, ptr @.str.hal_wave, i64 4)
  %ok_rf = icmp eq i32 %c_rf, 0
  %ok_wv = icmp eq i32 %c_wv, 0
  %ok_w = and i1 %ok_rf, %ok_wv
  br i1 %ok_w, label %scan_init, label %free_fail
scan_init:
  %ch_p = alloca i16, align 2
  %sr_p = alloca i32, align 4
  %pcm_p = alloca ptr, align 8
  %pbytes_p = alloca i32, align 4
  %pos_p = alloca i64, align 8
  store i16 1, ptr %ch_p, align 2
  %msr = load i32, ptr @__rts_mixer_sr, align 4
  store i32 %msr, ptr %sr_p, align 4
  store ptr null, ptr %pcm_p, align 8
  store i32 0, ptr %pbytes_p, align 4
  store i64 12, ptr %pos_p, align 8
  br label %scan_cond
scan_cond:
  %pos = load i64, ptr %pos_p, align 8
  %p8 = add i64 %pos, 8
  %h_ok = icmp ule i64 %p8, %fsz
  br i1 %h_ok, label %scan_body, label %after_scan
scan_body:
  %cp = getelementptr inbounds i8, ptr %raw, i64 %pos
  %szp = getelementptr inbounds i8, ptr %cp, i64 4
  %csz = load i32, ptr %szp, align 1
  %csz64 = zext i32 %csz to i64
  %end_c = add i64 %p8, %csz64
  %oob = icmp ugt i64 %end_c, %fsz
  br i1 %oob, label %after_scan, label %disp_c
disp_c:
  %cfmt = call i32 @memcmp(ptr %cp, ptr @.str.hal_fmt4, i64 4)
  %is_fmt = icmp eq i32 %cfmt, 0
  %ge16 = icmp uge i32 %csz, 16
  %do_fmt = and i1 %is_fmt, %ge16
  br i1 %do_fmt, label %on_fmt, label %chk_data
on_fmt:
  %fch_p = getelementptr inbounds i8, ptr %cp, i64 10
  %fsr_p = getelementptr inbounds i8, ptr %cp, i64 12
  %fch = load i16, ptr %fch_p, align 1
  %fsr = load i32, ptr %fsr_p, align 1
  store i16 %fch, ptr %ch_p, align 2
  store i32 %fsr, ptr %sr_p, align 4
  br label %scan_next
chk_data:
  %cdat = call i32 @memcmp(ptr %cp, ptr @.str.hal_data, i64 4)
  %is_dat = icmp eq i32 %cdat, 0
  br i1 %is_dat, label %on_data, label %scan_next
on_data:
  %dp = getelementptr inbounds i8, ptr %cp, i64 8
  store ptr %dp, ptr %pcm_p, align 8
  store i32 %csz, ptr %pbytes_p, align 4
  br label %scan_next
scan_next:
  %odd = and i64 %csz64, 1
  %nxt = add i64 %end_c, %odd
  store i64 %nxt, ptr %pos_p, align 8
  br label %scan_cond
after_scan:
  %pcm_ptr = load ptr, ptr %pcm_p, align 8
  %pbytes = load i32, ptr %pbytes_p, align 4
  %no_pp = icmp eq ptr %pcm_ptr, null
  %lt2 = icmp ult i32 %pbytes, 2
  %no_d = or i1 %no_pp, %lt2
  br i1 %no_d, label %free_fail, label %alloc_norm
alloc_norm:
  %wch = load i16, ptr %ch_p, align 2
  %is_st = icmp eq i16 %wch, 2
  %bpf = select i1 %is_st, i32 4, i32 2
  %frames = udiv i32 %pbytes, %bpf
  %fz = icmp eq i32 %frames, 0
  br i1 %fz, label %free_fail, label %do_alloc
do_alloc:
  %fr64 = zext i32 %frames to i64
  %norm = call ptr @calloc(i64 %fr64, i64 4)
  %nn = icmp eq ptr %norm, null
  br i1 %nn, label %free_fail, label %conv_init
conv_init:
  %ip = alloca i32, align 4
  store i32 0, ptr %ip, align 4
  br label %conv_cond
conv_cond:
  %i = load i32, ptr %ip, align 4
  %more = icmp ult i32 %i, %frames
  br i1 %more, label %conv_body, label %save_clip
conv_body:
  %i64 = zext i32 %i to i64
  br i1 %is_st, label %rd_st, label %rd_mono
rd_st:
  %off_s = mul i64 %i64, 4
  %off_r = add i64 %off_s, 2
  %pl = getelementptr inbounds i8, ptr %pcm_ptr, i64 %off_s
  %pr = getelementptr inbounds i8, ptr %pcm_ptr, i64 %off_r
  %sl16 = load i16, ptr %pl, align 1
  %sr16 = load i16, ptr %pr, align 1
  %sl32 = sext i16 %sl16 to i32
  %sr32 = sext i16 %sr16 to i32
  %ssum = add i32 %sl32, %sr32
  %savg = sdiv i32 %ssum, 2
  br label %put_s
rd_mono:
  %off_m = mul i64 %i64, 2
  %pm = getelementptr inbounds i8, ptr %pcm_ptr, i64 %off_m
  %sm16 = load i16, ptr %pm, align 1
  %sm32 = sext i16 %sm16 to i32
  br label %put_s
put_s:
  %s32 = phi i32 [ %savg, %rd_st ], [ %sm32, %rd_mono ]
  %sf = sitofp i32 %s32 to float
  %sn = fdiv float %sf, 32768.0
  %np = getelementptr inbounds float, ptr %norm, i64 %i64
  store float %sn, ptr %np, align 4
  %in = add i32 %i, 1
  store i32 %in, ptr %ip, align 4
  br label %conv_cond
save_clip:
  call void @free(ptr %raw)
  %slot64 = zext i32 %slot to i64
  %c_sp = getelementptr inbounds [16 x %rts_audio_clip_t], ptr @__rts_audio_clips, i64 0, i64 %slot64, i32 0
  %old_sp = load ptr, ptr %c_sp, align 8
  %has_old = icmp ne ptr %old_sp, null
  br i1 %has_old, label %free_old, label %store_new
free_old:
  call void @free(ptr %old_sp)
  br label %store_new
store_new:
  store ptr %norm, ptr %c_sp, align 8
  %c_cp = getelementptr inbounds [16 x %rts_audio_clip_t], ptr @__rts_audio_clips, i64 0, i64 %slot64, i32 1
  store i32 %frames, ptr %c_cp, align 8
  %wsr = load i32, ptr %sr_p, align 4
  %wsr_pos = icmp ugt i32 %wsr, 0
  %fin_sr = select i1 %wsr_pos, i32 %wsr, i32 %msr
  %c_srp = getelementptr inbounds [16 x %rts_audio_clip_t], ptr @__rts_audio_clips, i64 0, i64 %slot64, i32 2
  store i32 %fin_sr, ptr %c_srp, align 4
  ret i1 true
free_fail:
  %has_r = icmp ne ptr %raw, null
  br i1 %has_r, label %do_fr, label %ret_false
do_fr:
  call void @free(ptr %raw)
  br label %ret_false
ret_false:
  ret i1 false
}

define internal i32 @__rts_audio_mixer_play(ptr %audio, i32 %slot, float %gain, float %pan, float %lpf, i1 %looping) #0 {
entry:
  %s_bad = icmp uge i32 %slot, 16
  br i1 %s_bad, label %ret_neg, label %chk_clip
chk_clip:
  %slot64 = zext i32 %slot to i64
  %sp_p = getelementptr inbounds [16 x %rts_audio_clip_t], ptr @__rts_audio_clips, i64 0, i64 %slot64, i32 0
  %cnt_p = getelementptr inbounds [16 x %rts_audio_clip_t], ptr @__rts_audio_clips, i64 0, i64 %slot64, i32 1
  %sp = load ptr, ptr %sp_p, align 8
  %cnt = load i32, ptr %cnt_p, align 8
  %no_sp = icmp eq ptr %sp, null
  %no_cnt = icmp eq i32 %cnt, 0
  %bad_c = or i1 %no_sp, %no_cnt
  br i1 %bad_c, label %ret_neg, label %find_ch
find_ch:
  %ip = alloca i32, align 4
  store i32 0, ptr %ip, align 4
  br label %loop_c
loop_c:
  %i = load i32, ptr %ip, align 4
  %ok = icmp slt i32 %i, 16
  br i1 %ok, label %chk_act, label %ret_neg
chk_act:
  %i64 = sext i32 %i to i64
  %ap = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %i64, i32 8
  %av = load i8, ptr %ap, align 1
  %is_free = icmp eq i8 %av, 0
  br i1 %is_free, label %take_ch, label %nxt_c
take_ch:
  %p0 = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %i64, i32 0
  %p1 = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %i64, i32 1
  %p2 = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %i64, i32 2
  %p3 = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %i64, i32 3
  %p4 = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %i64, i32 4
  %p5 = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %i64, i32 5
  %p6 = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %i64, i32 6
  %p7 = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %i64, i32 7
  store i32 %slot, ptr %p0, align 4
  store i32 0, ptr %p1, align 4
  store float %gain, ptr %p2, align 4
  store float %pan, ptr %p3, align 4
  store float %lpf, ptr %p4, align 4
  store float 0.0, ptr %p5, align 4
  store float 0.0, ptr %p6, align 4
  %lb = zext i1 %looping to i8
  store i8 %lb, ptr %p7, align 1
  store i8 1, ptr %ap, align 1
  ret i32 %i
nxt_c:
  %in = add i32 %i, 1
  store i32 %in, ptr %ip, align 4
  br label %loop_c
ret_neg:
  ret i32 -1
}

define internal void @__rts_audio_mixer_set_channel(ptr %audio, i32 %ch, float %gain, float %pan, float %lpf) #0 {
entry:
  %lo = icmp slt i32 %ch, 0
  %hi = icmp sge i32 %ch, 16
  %bad = or i1 %lo, %hi
  br i1 %bad, label %done, label %upd
upd:
  %c64 = sext i32 %ch to i64
  %p2 = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %c64, i32 2
  %p3 = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %c64, i32 3
  %p4 = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %c64, i32 4
  store float %gain, ptr %p2, align 4
  store float %pan, ptr %p3, align 4
  store float %lpf, ptr %p4, align 4
  br label %done
done:
  ret void
}

define internal void @__rts_audio_mixer_stop_channel(ptr %audio, i32 %ch) #0 {
entry:
  %lo = icmp slt i32 %ch, 0
  %hi = icmp sge i32 %ch, 16
  %bad = or i1 %lo, %hi
  br i1 %bad, label %done, label %stop
stop:
  %c64 = sext i32 %ch to i64
  %ap = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %c64, i32 8
  store i8 0, ptr %ap, align 1
  br label %done
done:
  ret void
}

define internal i64 @__rts_audio_mixer_mix_frame(ptr %audio, %rts_slice_t %out_st) #0 {
entry:
  %dst = extractvalue %rts_slice_t %out_st, 0
  %ln = extractvalue %rts_slice_t %out_st, 1
  %dn = icmp eq ptr %dst, null
  %lt2 = icmp ult i64 %ln, 2
  %bad = or i1 %dn, %lt2
  br i1 %bad, label %ret0, label %init
init:
  %sf = udiv i64 %ln, 2
  %msr0 = load i32, ptr @__rts_mixer_sr, align 4
  %msr_ok = icmp ugt i32 %msr0, 0
  %msr = select i1 %msr_ok, i32 %msr0, i32 44100
  %srf = uitofp i32 %msr to float
  %dt = fdiv float 1.0, %srf
  %fp_p = alloca i64, align 8
  %sl_p = alloca float, align 4
  %sr_p = alloca float, align 4
  %cp_p = alloca i32, align 4
  store i64 0, ptr %fp_p, align 8
  br label %f_cond
f_cond:
  %f = load i64, ptr %fp_p, align 8
  %f_more = icmp ult i64 %f, %sf
  br i1 %f_more, label %f_body, label %ret_ok
f_body:
  store float 0.0, ptr %sl_p, align 4
  store float 0.0, ptr %sr_p, align 4
  store i32 0, ptr %cp_p, align 4
  br label %c_cond
c_cond:
  %c = load i32, ptr %cp_p, align 4
  %c_more = icmp slt i32 %c, 16
  br i1 %c_more, label %c_body, label %f_store
c_body:
  %c64 = sext i32 %c to i64
  %ch = getelementptr inbounds [16 x %rts_audio_ch_t], ptr @__rts_audio_chs, i64 0, i64 %c64
  %ap = getelementptr inbounds %rts_audio_ch_t, ptr %ch, i32 0, i32 8
  %act = load i8, ptr %ap, align 1
  %is_act = icmp ne i8 %act, 0
  br i1 %is_act, label %chk_clip, label %c_next
chk_clip:
  %ci_p = getelementptr inbounds %rts_audio_ch_t, ptr %ch, i32 0, i32 0
  %ci = load i32, ptr %ci_p, align 4
  %ci64 = zext i32 %ci to i64
  %cl_sp = getelementptr inbounds [16 x %rts_audio_clip_t], ptr @__rts_audio_clips, i64 0, i64 %ci64, i32 0
  %cl_cp = getelementptr inbounds [16 x %rts_audio_clip_t], ptr @__rts_audio_clips, i64 0, i64 %ci64, i32 1
  %smp = load ptr, ptr %cl_sp, align 8
  %scnt = load i32, ptr %cl_cp, align 8
  %no_smp = icmp eq ptr %smp, null
  %no_scnt = icmp eq i32 %scnt, 0
  %dead_c = or i1 %no_smp, %no_scnt
  br i1 %dead_c, label %kill_c, label %chk_cur
kill_c:
  store i8 0, ptr %ap, align 1
  br label %c_next
chk_cur:
  %cur_p = getelementptr inbounds %rts_audio_ch_t, ptr %ch, i32 0, i32 1
  %cur = load i32, ptr %cur_p, align 4
  %eof = icmp uge i32 %cur, %scnt
  br i1 %eof, label %on_eof, label %mix_s
on_eof:
  %lp_p = getelementptr inbounds %rts_audio_ch_t, ptr %ch, i32 0, i32 7
  %lp_v = load i8, ptr %lp_p, align 1
  %is_lp = icmp ne i8 %lp_v, 0
  br i1 %is_lp, label %wrap_c, label %kill_c
wrap_c:
  store i32 0, ptr %cur_p, align 4
  br label %mix_s
mix_s:
  %use_cur = load i32, ptr %cur_p, align 4
  %nx_cur = add i32 %use_cur, 1
  store i32 %nx_cur, ptr %cur_p, align 4
  %uc64 = zext i32 %use_cur to i64
  %s_ptr = getelementptr inbounds float, ptr %smp, i64 %uc64
  %raw_s = load float, ptr %s_ptr, align 4
  %gp = getelementptr inbounds %rts_audio_ch_t, ptr %ch, i32 0, i32 2
  %gv = load float, ptr %gp, align 4
  %sv = fmul float %raw_s, %gv
  %pp = getelementptr inbounds %rts_audio_ch_t, ptr %ch, i32 0, i32 3
  %pv = load float, ptr %pp, align 4
  %p_lo = fcmp olt float %pv, -1.0
  %p0 = select i1 %p_lo, float -1.0, float %pv
  %p_hi = fcmp ogt float %p0, 1.0
  %pc = select i1 %p_hi, float 1.0, float %p0
  %om_p = fsub float 1.0, %pc
  %op_p = fadd float 1.0, %pc
  %gl = fmul float %om_p, 0.5
  %gr = fmul float %op_p, 0.5
  %ls0 = fmul float %sv, %gl
  %rs0 = fmul float %sv, %gr
  %lpf_p = getelementptr inbounds %rts_audio_ch_t, ptr %ch, i32 0, i32 4
  %lpf = load float, ptr %lpf_p, align 4
  %l0 = fcmp ogt float %lpf, 1.0
  %l1 = fcmp olt float %lpf, 20000.0
  %do_lpf = and i1 %l0, %l1
  br i1 %do_lpf, label %apply_lpf, label %acc_s
apply_lpf:
  %w2pi = fmul float %lpf, 0x401921FB60000000
  %rc = fdiv float 1.0, %w2pi
  %rc_dt = fadd float %rc, %dt
  %alp = fdiv float %dt, %rc_dt
  %ll_p = getelementptr inbounds %rts_audio_ch_t, ptr %ch, i32 0, i32 5
  %lr_p = getelementptr inbounds %rts_audio_ch_t, ptr %ch, i32 0, i32 6
  %oll = load float, ptr %ll_p, align 4
  %olr = load float, ptr %lr_p, align 4
  %dl = fsub float %ls0, %oll
  %dr = fsub float %rs0, %olr
  %al_dl = fmul float %alp, %dl
  %al_dr = fmul float %alp, %dr
  %nll = fadd float %oll, %al_dl
  %nlr = fadd float %olr, %al_dr
  store float %nll, ptr %ll_p, align 4
  store float %nlr, ptr %lr_p, align 4
  br label %acc_s
acc_s:
  %ls = phi float [ %ls0, %mix_s ], [ %nll, %apply_lpf ]
  %rs = phi float [ %rs0, %mix_s ], [ %nlr, %apply_lpf ]
  %csl = load float, ptr %sl_p, align 4
  %csr = load float, ptr %sr_p, align 4
  %nsl = fadd float %csl, %ls
  %nsr = fadd float %csr, %rs
  store float %nsl, ptr %sl_p, align 4
  store float %nsr, ptr %sr_p, align 4
  br label %c_next
c_next:
  %cn = add i32 %c, 1
  store i32 %cn, ptr %cp_p, align 4
  br label %c_cond
f_store:
  %fl = load float, ptr %sl_p, align 4
  %fr = load float, ptr %sr_p, align 4
  %fls = fmul float %fl, 32767.0
  %frs = fmul float %fr, 32767.0
  %il0 = fptosi float %fls to i32
  %ir0 = fptosi float %frs to i32
  %ihl = icmp sgt i32 %il0, 32767
  %il1 = select i1 %ihl, i32 32767, i32 %il0
  %ill = icmp slt i32 %il1, -32768
  %il = select i1 %ill, i32 -32768, i32 %il1
  %ihr = icmp sgt i32 %ir0, 32767
  %ir1 = select i1 %ihr, i32 32767, i32 %ir0
  %irl = icmp slt i32 %ir1, -32768
  %ir = select i1 %irl, i32 -32768, i32 %ir1
  %il16 = trunc i32 %il to i16
  %ir16 = trunc i32 %ir to i16
  %f2 = mul i64 %f, 2
  %f2p1 = add i64 %f2, 1
  %pl_out = getelementptr inbounds i16, ptr %dst, i64 %f2
  %pr_out = getelementptr inbounds i16, ptr %dst, i64 %f2p1
  store i16 %il16, ptr %pl_out, align 2
  store i16 %ir16, ptr %pr_out, align 2
  %fn = add i64 %f, 1
  store i64 %fn, ptr %fp_p, align 8
  br label %f_cond
ret_ok:
  %out_n = mul i64 %sf, 2
  ret i64 %out_n
ret0:
  ret i64 0
}

define internal i1 @__rts_audio_mixer_submit_pcm(ptr %audio, %rts_slice_t %samples, i64 %frame_count) #0 {
entry:
  %an = icmp eq ptr %audio, null
  %dp = extractvalue %rts_slice_t %samples, 0
  %ln = extractvalue %rts_slice_t %samples, 1
  %dn = icmp eq ptr %dp, null
  %fz = icmp eq i64 %frame_count, 0
  %need = mul i64 %frame_count, 2
  %ov = icmp ugt i64 %need, %ln
  %b0 = or i1 %an, %dn
  %b1 = or i1 %fz, %ov
  %bad = or i1 %b0, %b1
  br i1 %bad, label %retf, label %ret_t
ret_t:
  ret i1 true
retf:
  ret i1 false
}

%rts_audio_stream_t = type { ptr, i32, i32, i32, i16, i8, i8 }
@__rts_audio_streams = internal global [4 x %rts_audio_stream_t] zeroinitializer, align 8

define internal i32 @__rts_audio_mixer_stream_open(ptr %audio, ptr %path, i1 %looping) #0 {
entry:
  %hdr = alloca [12 x i8], align 1
  %chk = alloca [8 x i8], align 1
  %fmt_b = alloca [16 x i8], align 1
  %pn = icmp eq ptr %path, null
  br i1 %pn, label %fail, label %find_slot
find_slot:
  %s0a = load i8, ptr getelementptr inbounds ([4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 0, i32 6), align 1
  %s0f = icmp eq i8 %s0a, 0
  br i1 %s0f, label %got_slot0, label %chk_s1
got_slot0:
  br label %open_f
chk_s1:
  %s1a = load i8, ptr getelementptr inbounds ([4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 1, i32 6), align 1
  %s1f = icmp eq i8 %s1a, 0
  br i1 %s1f, label %open_f, label %chk_s2
chk_s2:
  %s2a = load i8, ptr getelementptr inbounds ([4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 2, i32 6), align 1
  %s2f = icmp eq i8 %s2a, 0
  br i1 %s2f, label %open_f, label %chk_s3
chk_s3:
  %s3a = load i8, ptr getelementptr inbounds ([4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 3, i32 6), align 1
  %s3f = icmp eq i8 %s3a, 0
  br i1 %s3f, label %open_f, label %fail
open_f:
  %slot = phi i32 [ 0, %got_slot0 ], [ 1, %chk_s1 ], [ 2, %chk_s2 ], [ 3, %chk_s3 ]
  %fp = call ptr @fopen(ptr %path, ptr @.str.hal_rb)
  %fn = icmp eq ptr %fp, null
  br i1 %fn, label %fail, label %rd_hdr
rd_hdr:
  call void @llvm.memset.p0.i64(ptr %fmt_b, i8 0, i64 16, i1 false)
  %hn = call i64 @fread(ptr %hdr, i64 1, i64 12, ptr %fp)
  %h_ok = icmp eq i64 %hn, 12
  br i1 %h_ok, label %chk_rw, label %close_fail
chk_rw:
  %cr = call i32 @memcmp(ptr %hdr, ptr @.str.hal_riff, i64 4)
  %hwv = getelementptr inbounds [12 x i8], ptr %hdr, i64 0, i64 8
  %cw = call i32 @memcmp(ptr %hwv, ptr @.str.hal_wave, i64 4)
  %orw0 = icmp eq i32 %cr, 0
  %orw1 = icmp eq i32 %cw, 0
  %orw = and i1 %orw0, %orw1
  br i1 %orw, label %loop_chk, label %close_fail
loop_chk:
  %chn = call i64 @fread(ptr %chk, i64 1, i64 8, ptr %fp)
  %ch_ok = icmp eq i64 %chn, 8
  br i1 %ch_ok, label %chk_id, label %close_fail
chk_id:
  %csz_p = getelementptr inbounds [8 x i8], ptr %chk, i64 0, i64 4
  %csz = load i32, ptr %csz_p, align 1
  %isfmt = call i32 @memcmp(ptr %chk, ptr @.str.hal_fmt4, i64 4)
  %fmatch = icmp eq i32 %isfmt, 0
  br i1 %fmatch, label %do_fmt, label %chk_dat
do_fmt:
  %ge16 = icmp uge i32 %csz, 16
  br i1 %ge16, label %rd_fmt, label %skip_c
rd_fmt:
  %fnr = call i64 @fread(ptr %fmt_b, i64 1, i64 16, ptr %fp)
  %rem_f = sub i32 %csz, 16
  %odd_f = and i32 %csz, 1
  %sk_f = add i32 %rem_f, %odd_f
  %fsk_r = call i32 @fseek(ptr %fp, i32 %sk_f, i32 1)
  br label %loop_chk
chk_dat:
  %isdat = call i32 @memcmp(ptr %chk, ptr @.str.hal_data, i64 4)
  %dmatch = icmp eq i32 %isdat, 0
  br i1 %dmatch, label %got_dat, label %skip_c
skip_c:
  %odd_c = and i32 %csz, 1
  %sk_c = add i32 %csz, %odd_c
  %sk_r = call i32 @fseek(ptr %fp, i32 %sk_c, i32 1)
  br label %loop_chk
got_dat:
  %doff = call i32 @ftell(ptr %fp)
  %ch_p = getelementptr inbounds [16 x i8], ptr %fmt_b, i64 0, i64 2
  %wch = load i16, ptr %ch_p, align 1
  %s64 = zext i32 %slot to i64
  %sp_fp = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 0
  %sp_doff = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 1
  %sp_dbytes = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 2
  %sp_cur = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 3
  %sp_ch = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 4
  %sp_lp = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 5
  %sp_act = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 6
  store ptr %fp, ptr %sp_fp, align 8
  store i32 %doff, ptr %sp_doff, align 8
  store i32 %csz, ptr %sp_dbytes, align 4
  store i32 0, ptr %sp_cur, align 8
  store i16 %wch, ptr %sp_ch, align 4
  %lb = zext i1 %looping to i8
  store i8 %lb, ptr %sp_lp, align 2
  store i8 1, ptr %sp_act, align 1
  ret i32 %slot
close_fail:
  %cl_f = call i32 @fclose(ptr %fp)
  br label %fail
fail:
  ret i32 -1
}

define internal i64 @__rts_audio_mixer_stream_update(ptr %audio, i32 %sid, %rts_slice_t %out_st) #0 {
entry:
  %fi = alloca i64, align 8
  %s16 = alloca i16, align 2
  %s16_st = alloca [2 x i16], align 2
  %dst = extractvalue %rts_slice_t %out_st, 0
  %ln = extractvalue %rts_slice_t %out_st, 1
  %s_lo = icmp slt i32 %sid, 0
  %s_hi = icmp sge i32 %sid, 4
  %dn = icmp eq ptr %dst, null
  %lt2 = icmp ult i64 %ln, 2
  %b0 = or i1 %s_lo, %s_hi
  %b1 = or i1 %dn, %lt2
  %bad = or i1 %b0, %b1
  br i1 %bad, label %ret0, label %chk_act
chk_act:
  %s64 = sext i32 %sid to i64
  %sp_act = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 6
  %act = load i8, ptr %sp_act, align 1
  %is_act = icmp ne i8 %act, 0
  br i1 %is_act, label %init, label %ret0
init:
  %sp_fp = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 0
  %sp_doff = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 1
  %sp_dbytes = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 2
  %sp_cur = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 3
  %sp_ch = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 4
  %sp_lp = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 5
  %fp = load ptr, ptr %sp_fp, align 8
  %doff = load i32, ptr %sp_doff, align 8
  %dbytes = load i32, ptr %sp_dbytes, align 4
  %wch = load i16, ptr %sp_ch, align 4
  %lp_v = load i8, ptr %sp_lp, align 2
  %sf = udiv i64 %ln, 2
  %zbytes = mul i64 %sf, 4
  call void @llvm.memset.p0.i64(ptr %dst, i8 0, i64 %zbytes, i1 false)
  store i64 0, ptr %fi, align 8
  br label %loop_f
loop_f:
  %f = load i64, ptr %fi, align 8
  %f_ok = icmp ult i64 %f, %sf
  br i1 %f_ok, label %chk_eof, label %done
chk_eof:
  %cur = load i32, ptr %sp_cur, align 8
  %is_st = icmp eq i16 %wch, 2
  %bpf = select i1 %is_st, i32 4, i32 2
  %nxt_b = add i32 %cur, %bpf
  %eof = icmp ugt i32 %nxt_b, %dbytes
  br i1 %eof, label %on_eof, label %rd_smp
on_eof:
  %is_lp = icmp ne i8 %lp_v, 0
  br i1 %is_lp, label %wrap, label %done
wrap:
  %sk = call i32 @fseek(ptr %fp, i32 %doff, i32 0)
  store i32 0, ptr %sp_cur, align 8
  br label %rd_smp
rd_smp:
  %cur2 = load i32, ptr %sp_cur, align 8
  %f2 = mul i64 %f, 2
  %f2p1 = add i64 %f2, 1
  %pl = getelementptr inbounds i16, ptr %dst, i64 %f2
  %pr = getelementptr inbounds i16, ptr %dst, i64 %f2p1
  br i1 %is_st, label %do_st, label %do_mono
do_st:
  %ns_st = call i64 @fread(ptr %s16_st, i64 2, i64 2, ptr %fp)
  %st_ok = icmp eq i64 %ns_st, 2
  br i1 %st_ok, label %wr_st, label %done
wr_st:
  %sl_p = getelementptr inbounds [2 x i16], ptr %s16_st, i64 0, i64 0
  %sr_p = getelementptr inbounds [2 x i16], ptr %s16_st, i64 0, i64 1
  %sl = load i16, ptr %sl_p, align 2
  %sr = load i16, ptr %sr_p, align 2
  store i16 %sl, ptr %pl, align 2
  store i16 %sr, ptr %pr, align 2
  %ncur_st = add i32 %cur2, 4
  store i32 %ncur_st, ptr %sp_cur, align 8
  br label %nxt_f
do_mono:
  %ns_m = call i64 @fread(ptr %s16, i64 2, i64 1, ptr %fp)
  %m_ok = icmp eq i64 %ns_m, 1
  br i1 %m_ok, label %wr_m, label %done
wr_m:
  %sm = load i16, ptr %s16, align 2
  store i16 %sm, ptr %pl, align 2
  store i16 %sm, ptr %pr, align 2
  %ncur_m = add i32 %cur2, 2
  store i32 %ncur_m, ptr %sp_cur, align 8
  br label %nxt_f
nxt_f:
  %nf = add i64 %f, 1
  store i64 %nf, ptr %fi, align 8
  br label %loop_f
done:
  %written = load i64, ptr %fi, align 8
  %out_n = mul i64 %written, 2
  ret i64 %out_n
ret0:
  ret i64 0
}

define internal void @__rts_audio_mixer_stream_close(ptr %audio, i32 %sid) #0 {
entry:
  %s_lo = icmp slt i32 %sid, 0
  %s_hi = icmp sge i32 %sid, 4
  %bad = or i1 %s_lo, %s_hi
  br i1 %bad, label %done, label %chk
chk:
  %s64 = sext i32 %sid to i64
  %sp_fp = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 0
  %sp_act = getelementptr inbounds [4 x %rts_audio_stream_t], ptr @__rts_audio_streams, i64 0, i64 %s64, i32 6
  %fp = load ptr, ptr %sp_fp, align 8
  %has_f = icmp ne ptr %fp, null
  br i1 %has_f, label %cl, label %clr
cl:
  %rc = call i32 @fclose(ptr %fp)
  br label %clr
clr:
  store ptr null, ptr %sp_fp, align 8
  store i8 0, ptr %sp_act, align 1
  br label %done
done:
  ret void
}

@.str.hal_winmm = private unnamed_addr constant [10 x i8] c"winmm.dll\00", align 1
@.str.hal_wavein = private unnamed_addr constant [17 x i8] c"waveInGetNumDevs\00", align 1
@__rts_mic_ring = internal global [4096 x i16] zeroinitializer, align 2
@__rts_mic_w = internal global i32 0, align 4
@__rts_mic_r = internal global i32 0, align 4

define internal i1 @__rts_audio_input_open(ptr %mic, i32 %sr) #0 {
entry:
  %pos = icmp ugt i32 %sr, 0
  %usr = select i1 %pos, i32 %sr, i32 16000
  %f0 = getelementptr inbounds %rts_audio_input_t, ptr %mic, i32 0, i32 0
  %f1 = getelementptr inbounds %rts_audio_input_t, ptr %mic, i32 0, i32 1
  %f2 = getelementptr inbounds %rts_audio_input_t, ptr %mic, i32 0, i32 2
  %f3 = getelementptr inbounds %rts_audio_input_t, ptr %mic, i32 0, i32 3
  store i32 %usr, ptr %f0, align 4
  store i8 1, ptr %f1, align 1
  store i8 0, ptr %f2, align 1
  store ptr null, ptr %f3, align 8
  store i32 0, ptr @__rts_mic_w, align 4
  store i32 0, ptr @__rts_mic_r, align 4
  call void @llvm.memset.p0.i64(ptr @__rts_mic_ring, i8 0, i64 8192, i1 false)
  %is_smk = call i1 @__rts_window_is_smoke_test(ptr null)
  br i1 %is_smk, label %done, label %try_wm
try_wm:
  %wm = call ptr @LoadLibraryA(ptr @.str.hal_winmm)
  %has_wm = icmp ne ptr %wm, null
  br i1 %has_wm, label %chk_nd, label %done
chk_nd:
  %pnd = call ptr @GetProcAddress(ptr %wm, ptr @.str.hal_wavein)
  %has_p = icmp ne ptr %pnd, null
  br i1 %has_p, label %call_nd, label %done
call_nd:
  %nd = call i32 %pnd()
  %has_dev = icmp ugt i32 %nd, 0
  br i1 %has_dev, label %save_wm, label %done
save_wm:
  store ptr %wm, ptr %f3, align 8
  br label %done
done:
  ret i1 true
}

define internal void @__rts_audio_input_set_muted(ptr %mic, i1 %muted) #0 {
entry:
  %mb = zext i1 %muted to i8
  %f2 = getelementptr inbounds %rts_audio_input_t, ptr %mic, i32 0, i32 2
  store i8 %mb, ptr %f2, align 1
  br i1 %muted, label %clr, label %done
clr:
  %w = load i32, ptr @__rts_mic_w, align 4
  store i32 %w, ptr @__rts_mic_r, align 4
  call void @llvm.memset.p0.i64(ptr @__rts_mic_ring, i8 0, i64 8192, i1 false)
  br label %done
done:
  ret void
}

define internal i1 @__rts_audio_input_is_muted(ptr %mic) #0 {
entry:
  %f2 = getelementptr inbounds %rts_audio_input_t, ptr %mic, i32 0, i32 2
  %v = load i8, ptr %f2, align 1
  %r = icmp ne i8 %v, 0
  ret i1 %r
}

define internal i64 @__rts_audio_input_read_pcm(ptr %mic, %rts_slice_t %out) #0 {
entry:
  %dp = extractvalue %rts_slice_t %out, 0
  %ln = extractvalue %rts_slice_t %out, 1
  %f1 = getelementptr inbounds %rts_audio_input_t, ptr %mic, i32 0, i32 1
  %op = load i8, ptr %f1, align 1
  %closed = icmp eq i8 %op, 0
  %dn = icmp eq ptr %dp, null
  %lz = icmp eq i64 %ln, 0
  %b0 = or i1 %closed, %dn
  %bad = or i1 %b0, %lz
  br i1 %bad, label %ret0, label %chk_mute
chk_mute:
  %f2 = getelementptr inbounds %rts_audio_input_t, ptr %mic, i32 0, i32 2
  %mv = load i8, ptr %f2, align 1
  %is_m = icmp ne i8 %mv, 0
  br i1 %is_m, label %zero_out, label %rd_loop_init
zero_out:
  %zbytes = mul i64 %ln, 2
  call void @llvm.memset.p0.i64(ptr %dp, i8 0, i64 %zbytes, i1 false)
  ret i64 0
rd_loop_init:
  %np = alloca i64, align 8
  store i64 0, ptr %np, align 8
  br label %rd_cond
rd_cond:
  %n = load i64, ptr %np, align 8
  %rr = load i32, ptr @__rts_mic_r, align 4
  %rw = load i32, ptr @__rts_mic_w, align 4
  %n_ok = icmp ult i64 %n, %ln
  %r_ok = icmp ne i32 %rr, %rw
  %go = and i1 %n_ok, %r_ok
  br i1 %go, label %rd_body, label %ret_n
rd_body:
  %ri = and i32 %rr, 4095
  %ri64 = zext i32 %ri to i64
  %rp = getelementptr inbounds [4096 x i16], ptr @__rts_mic_ring, i64 0, i64 %ri64
  %sv = load i16, ptr %rp, align 2
  %out_el = getelementptr inbounds i16, ptr %dp, i64 %n
  store i16 %sv, ptr %out_el, align 2
  %rr_n = add i32 %rr, 1
  %nn = add i64 %n, 1
  store i32 %rr_n, ptr @__rts_mic_r, align 4
  store i64 %nn, ptr %np, align 8
  br label %rd_cond
ret_n:
  %fn = load i64, ptr %np, align 8
  ret i64 %fn
ret0:
  ret i64 0
}

define internal void @__rts_audio_input_close(ptr %mic) #0 {
entry:
  %f1 = getelementptr inbounds %rts_audio_input_t, ptr %mic, i32 0, i32 1
  %f3 = getelementptr inbounds %rts_audio_input_t, ptr %mic, i32 0, i32 3
  store i8 0, ptr %f1, align 1
  store ptr null, ptr %f3, align 8
  ret void
}

%rts_net_slot_t = type { i64, i8, i8, i16, i16 }
%rts_sockaddr_in_t = type { i16, i16, i32, [8 x i8] }
@__rts_net_slots = internal global [32 x %rts_net_slot_t] zeroinitializer, align 8
@__rts_net_wsa_ready = internal global i8 0, align 1
@__rts_ws2_dll = internal global ptr null, align 8
@.str.hal_ws2 = private unnamed_addr constant [11 x i8] c"ws2_32.dll\00", align 1
@.str.hal_wsa_start = private unnamed_addr constant [11 x i8] c"WSAStartup\00", align 1
@.str.hal_ioctl = private unnamed_addr constant [12 x i8] c"ioctlsocket\00", align 1
@.str.hal_sock = private unnamed_addr constant [7 x i8] c"socket\00", align 1
@.str.hal_bind = private unnamed_addr constant [5 x i8] c"bind\00", align 1
@.str.hal_close = private unnamed_addr constant [12 x i8] c"closesocket\00", align 1
@.str.hal_htons = private unnamed_addr constant [6 x i8] c"htons\00", align 1
@.str.hal_ntohs = private unnamed_addr constant [6 x i8] c"ntohs\00", align 1
@.str.hal_setsockopt = private unnamed_addr constant [11 x i8] c"setsockopt\00", align 1
@.str.hal_getsockname = private unnamed_addr constant [12 x i8] c"getsockname\00", align 1
@.str.hal_sendto = private unnamed_addr constant [7 x i8] c"sendto\00", align 1
@.str.hal_iaddr = private unnamed_addr constant [10 x i8] c"inet_addr\00", align 1
@.str.hal_recvfrom = private unnamed_addr constant [9 x i8] c"recvfrom\00", align 1
@.str.hal_ntoa = private unnamed_addr constant [10 x i8] c"inet_ntoa\00", align 1
@.str.hal_conn = private unnamed_addr constant [8 x i8] c"connect\00", align 1
@.str.hal_list = private unnamed_addr constant [7 x i8] c"listen\00", align 1
@.str.hal_acc = private unnamed_addr constant [7 x i8] c"accept\00", align 1
@.str.hal_send = private unnamed_addr constant [5 x i8] c"send\00", align 1
@.str.hal_recv = private unnamed_addr constant [5 x i8] c"recv\00", align 1

define internal i1 @__rts_net_ensure_init(ptr %net) #0 {
entry:
  %rdy = load i8, ptr @__rts_net_wsa_ready, align 1
  %is_rdy = icmp ne i8 %rdy, 0
  br i1 %is_rdy, label %already, label %init
already:
  %d0 = load ptr, ptr @__rts_ws2_dll, align 8
  %f0a = getelementptr inbounds %rts_network_socket_t, ptr %net, i32 0, i32 0
  %f1a = getelementptr inbounds %rts_network_socket_t, ptr %net, i32 0, i32 1
  store i8 1, ptr %f0a, align 1
  store ptr %d0, ptr %f1a, align 8
  ret i1 true
init:
  %dll = call ptr @LoadLibraryA(ptr @.str.hal_ws2)
  %dn = icmp eq ptr %dll, null
  br i1 %dn, label %fail, label %get_st
get_st:
  %pst = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_wsa_start)
  %psn = icmp eq ptr %pst, null
  br i1 %psn, label %fail, label %do_st
do_st:
  %wd = alloca [408 x i8], align 8
  call void @llvm.memset.p0.i64(ptr %wd, i8 0, i64 408, i1 false)
  %rc = call i32 %pst(i16 514, ptr %wd)
  %ok = icmp eq i32 %rc, 0
  br i1 %ok, label %save_ok, label %fail
save_ok:
  store ptr %dll, ptr @__rts_ws2_dll, align 8
  store i8 1, ptr @__rts_net_wsa_ready, align 1
  %f0b = getelementptr inbounds %rts_network_socket_t, ptr %net, i32 0, i32 0
  %f1b = getelementptr inbounds %rts_network_socket_t, ptr %net, i32 0, i32 1
  store i8 1, ptr %f0b, align 1
  store ptr %dll, ptr %f1b, align 8
  ret i1 true
fail:
  ret i1 false
}

define internal void @__rts_net_set_nonblocking(i64 %fd) #0 {
entry:
  %dll = load ptr, ptr @__rts_ws2_dll, align 8
  %dn = icmp eq ptr %dll, null
  br i1 %dn, label %done, label %get_fn
get_fn:
  %pio = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_ioctl)
  %pn = icmp eq ptr %pio, null
  br i1 %pn, label %done, label %call_io
call_io:
  %nb = alloca i32, align 4
  store i32 1, ptr %nb, align 4
  %rc = call i32 %pio(i64 %fd, i32 -2147195266, ptr %nb)
  br label %done
done:
  ret void
}

define internal void @__rts_net_enable_reuseaddr(i64 %fd, i16 %port) #0 {
entry:
  %pz = icmp eq i16 %port, 0
  br i1 %pz, label %done, label %chk_dll
chk_dll:
  %dll = load ptr, ptr @__rts_ws2_dll, align 8
  %dn = icmp eq ptr %dll, null
  br i1 %dn, label %done, label %get_fn
get_fn:
  %ps = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_setsockopt)
  %pn = icmp eq ptr %ps, null
  br i1 %pn, label %done, label %call_so
call_so:
  %opt = alloca i32, align 4
  store i32 1, ptr %opt, align 4
  %rc = call i32 %ps(i64 %fd, i32 65535, i32 4, ptr %opt, i32 4)
  br label %done
done:
  ret void
}

define internal i16 @__rts_net_query_local_port(i64 %fd, i16 %fallback) #0 {
entry:
  %dll = load ptr, ptr @__rts_ws2_dll, align 8
  %dn = icmp eq ptr %dll, null
  br i1 %dn, label %ret_fb, label %get_fn
get_fn:
  %pg = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_getsockname)
  %pn = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_ntohs)
  %b0 = icmp eq ptr %pg, null
  %b1 = icmp eq ptr %pn, null
  %bad = or i1 %b0, %b1
  br i1 %bad, label %ret_fb, label %call_gs
call_gs:
  %sa = alloca %rts_sockaddr_in_t, align 4
  call void @llvm.memset.p0.i64(ptr %sa, i8 0, i64 16, i1 false)
  %slen = alloca i32, align 4
  store i32 16, ptr %slen, align 4
  %rc = call i32 %pg(i64 %fd, ptr %sa, ptr %slen)
  %ok = icmp eq i32 %rc, 0
  br i1 %ok, label %conv_p, label %ret_fb
conv_p:
  %s1 = getelementptr inbounds %rts_sockaddr_in_t, ptr %sa, i32 0, i32 1
  %np = load i16, ptr %s1, align 2
  %hp = call i16 %pn(i16 %np)
  ret i16 %hp
ret_fb:
  ret i16 %fallback
}

define internal i32 @__rts_net_alloc_slot(i64 %fd, i1 %is_udp) #0 {
entry:
  %ip = alloca i32, align 4
  store i32 0, ptr %ip, align 4
  br label %cond
cond:
  %i = load i32, ptr %ip, align 4
  %ok = icmp slt i32 %i, 32
  br i1 %ok, label %body, label %fail
body:
  %i64 = sext i32 %i to i64
  %up = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %i64, i32 1
  %uv = load i8, ptr %up, align 1
  %free_s = icmp eq i8 %uv, 0
  br i1 %free_s, label %take, label %next
take:
  %fp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %i64, i32 0
  %tp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %i64, i32 2
  %lp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %i64, i32 3
  %pp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %i64, i32 4
  store i64 %fd, ptr %fp, align 8
  store i8 1, ptr %up, align 1
  %ub = zext i1 %is_udp to i8
  store i8 %ub, ptr %tp, align 1
  store i16 0, ptr %lp, align 2
  store i16 0, ptr %pp, align 2
  ret i32 %i
next:
  %in = add i32 %i, 1
  store i32 %in, ptr %ip, align 4
  br label %cond
fail:
  ret i32 -1
}

define internal i32 @__rts_net_udp_bind(ptr %net, i16 %port) #0 {
entry:
  %rdy = call i1 @__rts_net_ensure_init(ptr %net)
  br i1 %rdy, label %get_fns, label %ret_neg
get_fns:
  %dll = load ptr, ptr @__rts_ws2_dll, align 8
  %ps = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_sock)
  %pb = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_bind)
  %pc = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_close)
  %ph = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_htons)
  %ns = icmp eq ptr %ps, null
  %nb = icmp eq ptr %pb, null
  %nc = icmp eq ptr %pc, null
  %nh = icmp eq ptr %ph, null
  %b0 = or i1 %ns, %nb
  %b1 = or i1 %nc, %nh
  %bad = or i1 %b0, %b1
  br i1 %bad, label %ret_neg, label %open_s
open_s:
  %fd = call i64 %ps(i32 2, i32 2, i32 17)
  %inv = icmp eq i64 %fd, -1
  br i1 %inv, label %ret_neg, label %do_bind
do_bind:
  call void @__rts_net_enable_reuseaddr(i64 %fd, i16 %port)
  %sa = alloca %rts_sockaddr_in_t, align 4
  call void @llvm.memset.p0.i64(ptr %sa, i8 0, i64 16, i1 false)
  %s0 = getelementptr inbounds %rts_sockaddr_in_t, ptr %sa, i32 0, i32 0
  %s1 = getelementptr inbounds %rts_sockaddr_in_t, ptr %sa, i32 0, i32 1
  store i16 2, ptr %s0, align 2
  %np = call i16 %ph(i16 %port)
  store i16 %np, ptr %s1, align 2
  %rc = call i32 %pb(i64 %fd, ptr %sa, i32 16)
  %ok = icmp eq i32 %rc, 0
  br i1 %ok, label %reg_s, label %cls_neg
reg_s:
  call void @__rts_net_set_nonblocking(i64 %fd)
  %slot = call i32 @__rts_net_alloc_slot(i64 %fd, i1 true)
  %sl_bad = icmp slt i32 %slot, 0
  br i1 %sl_bad, label %cls_neg, label %ret_slot
ret_slot:
  %sl64 = sext i32 %slot to i64
  %qlp = call i16 @__rts_net_query_local_port(i64 %fd, i16 %port)
  %lpp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %sl64, i32 3
  store i16 %qlp, ptr %lpp, align 2
  ret i32 %slot
cls_neg:
  %cc = call i32 %pc(i64 %fd)
  br label %ret_neg
ret_neg:
  ret i32 -1
}

define internal i32 @__rts_net_udp_send_to(ptr %net, i32 %sock, ptr %ip, i16 %port, %rts_slice_t %data) #0 {
entry:
  %rdy = call i1 @__rts_net_ensure_init(ptr %net)
  %s_lo = icmp slt i32 %sock, 0
  %s_hi = icmp sge i32 %sock, 32
  %in = icmp eq ptr %ip, null
  %dp = extractvalue %rts_slice_t %data, 0
  %dl = extractvalue %rts_slice_t %data, 1
  %dn = icmp eq ptr %dp, null
  %b0 = or i1 %s_lo, %s_hi
  %b1 = or i1 %in, %dn
  %b2 = or i1 %b0, %b1
  %nrdy = xor i1 %rdy, true
  %bad = or i1 %nrdy, %b2
  br i1 %bad, label %ret_neg, label %chk_slot
chk_slot:
  %s64 = sext i32 %sock to i64
  %up = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 1
  %uv = load i8, ptr %up, align 1
  %unused = icmp eq i8 %uv, 0
  br i1 %unused, label %ret_neg, label %get_fns
get_fns:
  %fp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 0
  %fd = load i64, ptr %fp, align 8
  %dll = load ptr, ptr @__rts_ws2_dll, align 8
  %pst = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_sendto)
  %ph = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_htons)
  %pia = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_iaddr)
  %n0 = icmp eq ptr %pst, null
  %n1 = icmp eq ptr %ph, null
  %n2 = icmp eq ptr %pia, null
  %b3 = or i1 %n0, %n1
  %b4 = or i1 %b3, %n2
  br i1 %b4, label %ret_neg, label %do_send
do_send:
  %dst = alloca %rts_sockaddr_in_t, align 4
  call void @llvm.memset.p0.i64(ptr %dst, i8 0, i64 16, i1 false)
  %s0 = getelementptr inbounds %rts_sockaddr_in_t, ptr %dst, i32 0, i32 0
  %s1 = getelementptr inbounds %rts_sockaddr_in_t, ptr %dst, i32 0, i32 1
  %s2 = getelementptr inbounds %rts_sockaddr_in_t, ptr %dst, i32 0, i32 2
  store i16 2, ptr %s0, align 2
  %np = call i16 %ph(i16 %port)
  %ia = call i32 %pia(ptr %ip)
  store i16 %np, ptr %s1, align 2
  store i32 %ia, ptr %s2, align 4
  %dl32 = trunc i64 %dl to i32
  %r = call i32 %pst(i64 %fd, ptr %dp, i32 %dl32, i32 0, ptr %dst, i32 16)
  ret i32 %r
ret_neg:
  ret i32 -1
}

define internal i32 @__rts_net_udp_recv_from(ptr %net, i32 %sock, %rts_slice_t %out, %rts_slice_t %sender_ip) #0 {
entry:
  %rdy = call i1 @__rts_net_ensure_init(ptr %net)
  %s_lo = icmp slt i32 %sock, 0
  %s_hi = icmp sge i32 %sock, 32
  %op = extractvalue %rts_slice_t %out, 0
  %ol = extractvalue %rts_slice_t %out, 1
  %on = icmp eq ptr %op, null
  %oz = icmp eq i64 %ol, 0
  %b0 = or i1 %s_lo, %s_hi
  %b1 = or i1 %on, %oz
  %b2 = or i1 %b0, %b1
  %nrdy = xor i1 %rdy, true
  %bad = or i1 %nrdy, %b2
  br i1 %bad, label %ret_neg, label %chk_slot
chk_slot:
  %s64 = sext i32 %sock to i64
  %up = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 1
  %uv = load i8, ptr %up, align 1
  %unused = icmp eq i8 %uv, 0
  br i1 %unused, label %ret_neg, label %get_fns
get_fns:
  %fp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 0
  %fd = load i64, ptr %fp, align 8
  %dll = load ptr, ptr @__rts_ws2_dll, align 8
  %prf = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_recvfrom)
  %pnt = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_ntoa)
  %n0 = icmp eq ptr %prf, null
  br i1 %n0, label %ret_neg, label %do_rf
do_rf:
  %src = alloca %rts_sockaddr_in_t, align 4
  call void @llvm.memset.p0.i64(ptr %src, i8 0, i64 16, i1 false)
  %slen = alloca i32, align 4
  store i32 16, ptr %slen, align 4
  %ol32 = trunc i64 %ol to i32
  %n = call i32 %prf(i64 %fd, ptr %op, i32 %ol32, i32 0, ptr %src, ptr %slen)
  %got = icmp sgt i32 %n, 0
  br i1 %got, label %rec_port, label %chk_ip
rec_port:
  %pnh = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_ntohs)
  %has_nh = icmp ne ptr %pnh, null
  br i1 %has_nh, label %do_nh, label %chk_ip
do_nh:
  %sp_p = getelementptr inbounds %rts_sockaddr_in_t, ptr %src, i32 0, i32 1
  %raw_p = load i16, ptr %sp_p, align 2
  %host_p = call i16 %pnh(i16 %raw_p)
  %ppp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 4
  store i16 %host_p, ptr %ppp, align 2
  br label %chk_ip
chk_ip:
  %sip = extractvalue %rts_slice_t %sender_ip, 0
  %sil = extractvalue %rts_slice_t %sender_ip, 1
  %has_sp = icmp ne ptr %sip, null
  %has_sl = icmp ugt i64 %sil, 0
  %has_nt = icmp ne ptr %pnt, null
  %w0 = and i1 %got, %has_sp
  %w1 = and i1 %has_sl, %has_nt
  %wr_ip = and i1 %w0, %w1
  br i1 %wr_ip, label %copy_ip, label %fin
copy_ip:
  %s2 = getelementptr inbounds %rts_sockaddr_in_t, ptr %src, i32 0, i32 2
  %addr = load i32, ptr %s2, align 4
  %ips = call ptr %pnt(i32 %addr)
  %ips_ok = icmp ne ptr %ips, null
  br i1 %ips_ok, label %do_cip, label %fin
do_cip:
  %ipl = call i64 @strlen(ptr %ips)
  %maxl = sub i64 %sil, 1
  %clmp = icmp ugt i64 %ipl, %maxl
  %ul = select i1 %clmp, i64 %maxl, i64 %ipl
  call void @llvm.memcpy.p0.p0.i64(ptr %sip, ptr %ips, i64 %ul, i1 false)
  %zp = getelementptr inbounds i8, ptr %sip, i64 %ul
  store i8 0, ptr %zp, align 1
  br label %fin
fin:
  %ge0 = icmp sge i32 %n, 0
  %r = select i1 %ge0, i32 %n, i32 -1
  ret i32 %r
ret_neg:
  ret i32 -1
}

define internal i32 @__rts_net_tcp_connect(ptr %net, ptr %ip, i16 %port) #0 {
entry:
  %rdy = call i1 @__rts_net_ensure_init(ptr %net)
  %in = icmp eq ptr %ip, null
  %nrdy = xor i1 %rdy, true
  %bad = or i1 %nrdy, %in
  br i1 %bad, label %ret_neg, label %get_fns
get_fns:
  %dll = load ptr, ptr @__rts_ws2_dll, align 8
  %ps = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_sock)
  %pcn = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_conn)
  %pc = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_close)
  %ph = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_htons)
  %pia = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_iaddr)
  %n0 = icmp eq ptr %ps, null
  %n1 = icmp eq ptr %pcn, null
  %n2 = icmp eq ptr %pc, null
  %n3 = icmp eq ptr %ph, null
  %n4 = icmp eq ptr %pia, null
  %b0 = or i1 %n0, %n1
  %b1 = or i1 %n2, %n3
  %b2 = or i1 %b0, %b1
  %b3 = or i1 %b2, %n4
  br i1 %b3, label %ret_neg, label %open_s
open_s:
  %fd = call i64 %ps(i32 2, i32 1, i32 6)
  %inv = icmp eq i64 %fd, -1
  br i1 %inv, label %ret_neg, label %do_conn
do_conn:
  %sa = alloca %rts_sockaddr_in_t, align 4
  call void @llvm.memset.p0.i64(ptr %sa, i8 0, i64 16, i1 false)
  %s0 = getelementptr inbounds %rts_sockaddr_in_t, ptr %sa, i32 0, i32 0
  %s1 = getelementptr inbounds %rts_sockaddr_in_t, ptr %sa, i32 0, i32 1
  %s2 = getelementptr inbounds %rts_sockaddr_in_t, ptr %sa, i32 0, i32 2
  store i16 2, ptr %s0, align 2
  %np = call i16 %ph(i16 %port)
  %ia = call i32 %pia(ptr %ip)
  store i16 %np, ptr %s1, align 2
  store i32 %ia, ptr %s2, align 4
  %rc = call i32 %pcn(i64 %fd, ptr %sa, i32 16)
  %ok = icmp eq i32 %rc, 0
  br i1 %ok, label %reg_s, label %cls_neg
reg_s:
  call void @__rts_net_set_nonblocking(i64 %fd)
  %slot = call i32 @__rts_net_alloc_slot(i64 %fd, i1 false)
  %sl_bad = icmp slt i32 %slot, 0
  br i1 %sl_bad, label %cls_neg, label %ret_slot
ret_slot:
  ret i32 %slot
cls_neg:
  %cc = call i32 %pc(i64 %fd)
  br label %ret_neg
ret_neg:
  ret i32 -1
}

define internal i32 @__rts_net_tcp_listen(ptr %net, i16 %port) #0 {
entry:
  %rdy = call i1 @__rts_net_ensure_init(ptr %net)
  br i1 %rdy, label %get_fns, label %ret_neg
get_fns:
  %dll = load ptr, ptr @__rts_ws2_dll, align 8
  %ps = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_sock)
  %pb = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_bind)
  %pl = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_list)
  %pc = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_close)
  %ph = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_htons)
  %n0 = icmp eq ptr %ps, null
  %n1 = icmp eq ptr %pb, null
  %n2 = icmp eq ptr %pl, null
  %n3 = icmp eq ptr %pc, null
  %n4 = icmp eq ptr %ph, null
  %b0 = or i1 %n0, %n1
  %b1 = or i1 %n2, %n3
  %b2 = or i1 %b0, %b1
  %b3 = or i1 %b2, %n4
  br i1 %b3, label %ret_neg, label %open_s
open_s:
  %fd = call i64 %ps(i32 2, i32 1, i32 6)
  %inv = icmp eq i64 %fd, -1
  br i1 %inv, label %ret_neg, label %do_bl
do_bl:
  call void @__rts_net_enable_reuseaddr(i64 %fd, i16 %port)
  %sa = alloca %rts_sockaddr_in_t, align 4
  call void @llvm.memset.p0.i64(ptr %sa, i8 0, i64 16, i1 false)
  %s0 = getelementptr inbounds %rts_sockaddr_in_t, ptr %sa, i32 0, i32 0
  %s1 = getelementptr inbounds %rts_sockaddr_in_t, ptr %sa, i32 0, i32 1
  store i16 2, ptr %s0, align 2
  %np = call i16 %ph(i16 %port)
  store i16 %np, ptr %s1, align 2
  %rc0 = call i32 %pb(i64 %fd, ptr %sa, i32 16)
  %ok0 = icmp eq i32 %rc0, 0
  br i1 %ok0, label %do_l, label %cls_neg
do_l:
  %rc1 = call i32 %pl(i64 %fd, i32 8)
  %ok1 = icmp eq i32 %rc1, 0
  br i1 %ok1, label %reg_s, label %cls_neg
reg_s:
  call void @__rts_net_set_nonblocking(i64 %fd)
  %slot = call i32 @__rts_net_alloc_slot(i64 %fd, i1 false)
  %sl_bad = icmp slt i32 %slot, 0
  br i1 %sl_bad, label %cls_neg, label %ret_slot
ret_slot:
  %sl64 = sext i32 %slot to i64
  %qlp = call i16 @__rts_net_query_local_port(i64 %fd, i16 %port)
  %lpp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %sl64, i32 3
  store i16 %qlp, ptr %lpp, align 2
  ret i32 %slot
cls_neg:
  %cc = call i32 %pc(i64 %fd)
  br label %ret_neg
ret_neg:
  ret i32 -1
}

define internal i32 @__rts_net_tcp_accept(ptr %net, i32 %listener) #0 {
entry:
  %rdy = call i1 @__rts_net_ensure_init(ptr %net)
  %s_lo = icmp slt i32 %listener, 0
  %s_hi = icmp sge i32 %listener, 32
  %b0 = or i1 %s_lo, %s_hi
  %nrdy = xor i1 %rdy, true
  %bad = or i1 %nrdy, %b0
  br i1 %bad, label %ret_neg, label %chk_slot
chk_slot:
  %s64 = sext i32 %listener to i64
  %up = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 1
  %uv = load i8, ptr %up, align 1
  %unused = icmp eq i8 %uv, 0
  br i1 %unused, label %ret_neg, label %get_fns
get_fns:
  %fp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 0
  %fd = load i64, ptr %fp, align 8
  %dll = load ptr, ptr @__rts_ws2_dll, align 8
  %pa = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_acc)
  %pc = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_close)
  %na = icmp eq ptr %pa, null
  %nc = icmp eq ptr %pc, null
  %badf = or i1 %na, %nc
  br i1 %badf, label %ret_neg, label %do_acc
do_acc:
  %ca = alloca %rts_sockaddr_in_t, align 4
  call void @llvm.memset.p0.i64(ptr %ca, i8 0, i64 16, i1 false)
  %clen = alloca i32, align 4
  store i32 16, ptr %clen, align 4
  %cfd = call i64 %pa(i64 %fd, ptr %ca, ptr %clen)
  %inv = icmp eq i64 %cfd, -1
  br i1 %inv, label %ret_neg, label %reg_s
reg_s:
  call void @__rts_net_set_nonblocking(i64 %cfd)
  %slot = call i32 @__rts_net_alloc_slot(i64 %cfd, i1 false)
  %sl_bad = icmp slt i32 %slot, 0
  br i1 %sl_bad, label %cls_neg, label %ret_slot
ret_slot:
  ret i32 %slot
cls_neg:
  %cc = call i32 %pc(i64 %cfd)
  br label %ret_neg
ret_neg:
  ret i32 -1
}

define internal i32 @__rts_net_tcp_send(ptr %net, i32 %sock, %rts_slice_t %data) #0 {
entry:
  %rdy = call i1 @__rts_net_ensure_init(ptr %net)
  %s_lo = icmp slt i32 %sock, 0
  %s_hi = icmp sge i32 %sock, 32
  %dp = extractvalue %rts_slice_t %data, 0
  %dl = extractvalue %rts_slice_t %data, 1
  %dn = icmp eq ptr %dp, null
  %b0 = or i1 %s_lo, %s_hi
  %b1 = or i1 %b0, %dn
  %nrdy = xor i1 %rdy, true
  %bad = or i1 %nrdy, %b1
  br i1 %bad, label %ret_neg, label %chk_slot
chk_slot:
  %s64 = sext i32 %sock to i64
  %up = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 1
  %uv = load i8, ptr %up, align 1
  %unused = icmp eq i8 %uv, 0
  br i1 %unused, label %ret_neg, label %get_fn
get_fn:
  %fp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 0
  %fd = load i64, ptr %fp, align 8
  %dll = load ptr, ptr @__rts_ws2_dll, align 8
  %ps = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_send)
  %ns = icmp eq ptr %ps, null
  br i1 %ns, label %ret_neg, label %do_s
do_s:
  %dl32 = trunc i64 %dl to i32
  %r = call i32 %ps(i64 %fd, ptr %dp, i32 %dl32, i32 0)
  ret i32 %r
ret_neg:
  ret i32 -1
}

define internal i32 @__rts_net_tcp_recv(ptr %net, i32 %sock, %rts_slice_t %out) #0 {
entry:
  %rdy = call i1 @__rts_net_ensure_init(ptr %net)
  %s_lo = icmp slt i32 %sock, 0
  %s_hi = icmp sge i32 %sock, 32
  %op = extractvalue %rts_slice_t %out, 0
  %ol = extractvalue %rts_slice_t %out, 1
  %on = icmp eq ptr %op, null
  %oz = icmp eq i64 %ol, 0
  %b0 = or i1 %s_lo, %s_hi
  %b1 = or i1 %on, %oz
  %b2 = or i1 %b0, %b1
  %nrdy = xor i1 %rdy, true
  %bad = or i1 %nrdy, %b2
  br i1 %bad, label %ret_neg, label %chk_slot
chk_slot:
  %s64 = sext i32 %sock to i64
  %up = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 1
  %uv = load i8, ptr %up, align 1
  %unused = icmp eq i8 %uv, 0
  br i1 %unused, label %ret_neg, label %get_fn
get_fn:
  %fp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 0
  %fd = load i64, ptr %fp, align 8
  %dll = load ptr, ptr @__rts_ws2_dll, align 8
  %pr = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_recv)
  %nr = icmp eq ptr %pr, null
  br i1 %nr, label %ret_neg, label %do_r
do_r:
  %ol32 = trunc i64 %ol to i32
  %r = call i32 %pr(i64 %fd, ptr %op, i32 %ol32, i32 0)
  ret i32 %r
ret_neg:
  ret i32 -1
}

define internal i16 @__rts_net_local_port(ptr %net, i32 %sock) #0 {
entry:
  %lo = icmp slt i32 %sock, 0
  %hi = icmp sge i32 %sock, 32
  %bad = or i1 %lo, %hi
  br i1 %bad, label %ret0, label %chk
chk:
  %s64 = sext i32 %sock to i64
  %up = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 1
  %uv = load i8, ptr %up, align 1
  %unused = icmp eq i8 %uv, 0
  br i1 %unused, label %ret0, label %ld
ld:
  %lp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 3
  %v = load i16, ptr %lp, align 2
  ret i16 %v
ret0:
  ret i16 0
}

define internal i16 @__rts_net_udp_last_peer_port(ptr %net, i32 %sock) #0 {
entry:
  %lo = icmp slt i32 %sock, 0
  %hi = icmp sge i32 %sock, 32
  %bad = or i1 %lo, %hi
  br i1 %bad, label %ret0, label %chk
chk:
  %s64 = sext i32 %sock to i64
  %up = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 1
  %uv = load i8, ptr %up, align 1
  %unused = icmp eq i8 %uv, 0
  br i1 %unused, label %ret0, label %ld
ld:
  %pp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 4
  %v = load i16, ptr %pp, align 2
  ret i16 %v
ret0:
  ret i16 0
}

define internal i32 @__rts_net_udp_recv_from_peer(ptr %net, i32 %sock, %rts_slice_t %out, %rts_slice_t %sender_ip, %rts_slice_t %sender_port) #0 {
entry:
  %n = call i32 @__rts_net_udp_recv_from(ptr %net, i32 %sock, %rts_slice_t %out, %rts_slice_t %sender_ip)
  %got = icmp sgt i32 %n, 0
  %pp = extractvalue %rts_slice_t %sender_port, 0
  %pl = extractvalue %rts_slice_t %sender_port, 1
  %has_p = icmp ne ptr %pp, null
  %has_l = icmp ugt i64 %pl, 0
  %w0 = and i1 %got, %has_p
  %wr = and i1 %w0, %has_l
  br i1 %wr, label %st_p, label %done
st_p:
  %p = call i16 @__rts_net_udp_last_peer_port(ptr %net, i32 %sock)
  store i16 %p, ptr %pp, align 2
  br label %done
done:
  ret i32 %n
}

define internal i32 @__rts_net_udp_send_to_len(ptr %net, i32 %sock, ptr %ip, i16 %port, %rts_slice_t %data, i64 %byte_len) #0 {
entry:
  %dl = extractvalue %rts_slice_t %data, 1
  %ov = icmp ugt i64 %byte_len, %dl
  br i1 %ov, label %ret_neg, label %sub
sub:
  %sub_s = insertvalue %rts_slice_t %data, i64 %byte_len, 1
  %r = call i32 @__rts_net_udp_send_to(ptr %net, i32 %sock, ptr %ip, i16 %port, %rts_slice_t %sub_s)
  ret i32 %r
ret_neg:
  ret i32 -1
}

define internal i32 @__rts_net_tcp_send_len(ptr %net, i32 %sock, %rts_slice_t %data, i64 %byte_len) #0 {
entry:
  %dl = extractvalue %rts_slice_t %data, 1
  %ov = icmp ugt i64 %byte_len, %dl
  br i1 %ov, label %ret_neg, label %sub
sub:
  %sub_s = insertvalue %rts_slice_t %data, i64 %byte_len, 1
  %r = call i32 @__rts_net_tcp_send(ptr %net, i32 %sock, %rts_slice_t %sub_s)
  ret i32 %r
ret_neg:
  ret i32 -1
}

define internal void @__rts_net_close_socket(ptr %net, i32 %sock) #0 {
entry:
  %s_lo = icmp slt i32 %sock, 0
  %s_hi = icmp sge i32 %sock, 32
  %bad = or i1 %s_lo, %s_hi
  br i1 %bad, label %done, label %chk_slot
chk_slot:
  %s64 = sext i32 %sock to i64
  %up = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 1
  %uv = load i8, ptr %up, align 1
  %unused = icmp eq i8 %uv, 0
  br i1 %unused, label %done, label %cls
cls:
  %fp = getelementptr inbounds [32 x %rts_net_slot_t], ptr @__rts_net_slots, i64 0, i64 %s64, i32 0
  %fd = load i64, ptr %fp, align 8
  %dll = load ptr, ptr @__rts_ws2_dll, align 8
  %hd = icmp ne ptr %dll, null
  br i1 %hd, label %get_pc, label %clr
get_pc:
  %pc = call ptr @GetProcAddress(ptr %dll, ptr @.str.hal_close)
  %hp = icmp ne ptr %pc, null
  br i1 %hp, label %call_c, label %clr
call_c:
  %rc = call i32 %pc(i64 %fd)
  br label %clr
clr:
  store i8 0, ptr %up, align 1
  store i64 0, ptr %fp, align 8
  br label %done
done:
  ret void
}

define internal float @__rts_clock_tick_frame_fps(ptr %clk, i32 %target_fps) #0 {
entry:
  %has_fps = icmp ugt i32 %target_fps, 0
  %fps_f0 = uitofp i32 %target_fps to float
  %fps_f = select i1 %has_fps, float %fps_f0, float 60.0
  %target_dt = fdiv float 1.0, %fps_f
  %init_p = getelementptr inbounds %rts_monotonic_clock_t, ptr %clk, i32 0, i32 4
  %init_v = load i8, ptr %init_p, align 1
  %not_init = icmp eq i8 %init_v, 0
  br i1 %not_init, label %do_init, label %tick
do_init:
  %fq_p = getelementptr inbounds %rts_monotonic_clock_t, ptr %clk, i32 0, i32 1
  %nq_p = getelementptr inbounds %rts_monotonic_clock_t, ptr %clk, i32 0, i32 2
  %r_fq = call i32 @QueryPerformanceFrequency(ptr %fq_p)
  %r_nq = call i32 @QueryPerformanceCounter(ptr %nq_p)
  store i8 1, ptr %init_p, align 1
  %lms0 = fmul float %target_dt, 1000.0
  %lms_p0 = getelementptr inbounds %rts_monotonic_clock_t, ptr %clk, i32 0, i32 3
  store float %lms0, ptr %lms_p0, align 4
  ret float %target_dt
tick:
  %now_s = alloca i64, align 8
  %r_now = call i32 @QueryPerformanceCounter(ptr %now_s)
  %now_i = load i64, ptr %now_s, align 8
  %prev_p = getelementptr inbounds %rts_monotonic_clock_t, ptr %clk, i32 0, i32 2
  %prev_i = load i64, ptr %prev_p, align 8
  %fq_p1 = getelementptr inbounds %rts_monotonic_clock_t, ptr %clk, i32 0, i32 1
  %fq_i = load i64, ptr %fq_p1, align 8
  %fq_ok = icmp ugt i64 %fq_i, 0
  %fq_f0 = uitofp i64 %fq_i to double
  %fq_d = select i1 %fq_ok, double %fq_f0, double 1000000.0
  %delta_i = sub i64 %now_i, %prev_i
  %delta_d = uitofp i64 %delta_i to double
  %ms_num = fmul double %delta_d, 1000.0
  %el_ms0 = fdiv double %ms_num, %fq_d
  %tdt_d = fpext float %target_dt to double
  %tgt_ms = fmul double %tdt_d, 1000.0
  %el_p1 = fadd double %el_ms0, 1.0
  %need_sl = fcmp olt double %el_p1, %tgt_ms
  br i1 %need_sl, label %do_sleep, label %finish
do_sleep:
  %is_smk = call i1 @__rts_window_is_smoke_test(ptr null)
  %not_smk = xor i1 %is_smk, true
  %rem_d = fsub double %tgt_ms, %el_ms0
  %w_i0 = fptoui double %rem_d to i32
  %w_pos = icmp ugt i32 %w_i0, 0
  %w_cap = icmp ult i32 %w_i0, 250
  %w_ok0 = and i1 %w_pos, %w_cap
  %w_ok = and i1 %w_ok0, %not_smk
  br i1 %w_ok, label %sl_call, label %finish
sl_call:
  call void @Sleep(i32 %w_i0)
  %r_now2 = call i32 @QueryPerformanceCounter(ptr %now_s)
  %now_i2 = load i64, ptr %now_s, align 8
  %d_i2 = sub i64 %now_i2, %prev_i
  %d_d2 = uitofp i64 %d_i2 to double
  %m_n2 = fmul double %d_d2, 1000.0
  %el_ms2 = fdiv double %m_n2, %fq_d
  br label %finish
finish:
  %el_ms = phi double [ %el_ms0, %tick ], [ %el_ms0, %do_sleep ], [ %el_ms2, %sl_call ]
  %now_fin = load i64, ptr %now_s, align 8
  store i64 %now_fin, ptr %prev_p, align 8
  %el_f = fptrunc double %el_ms to float
  %lms_p1 = getelementptr inbounds %rts_monotonic_clock_t, ptr %clk, i32 0, i32 3
  store float %el_f, ptr %lms_p1, align 4
  %dt_d = fmul double %el_ms, 0x3F50624DD2F1A9FC
  %dt0 = fptrunc double %dt_d to float
  %le0 = fcmp ole float %dt0, 0.0
  %dt1 = select i1 %le0, float %target_dt, float %dt0
  %gt_max = fcmp ogt float %dt1, 0x3FA99999A0000000
  %dt = select i1 %gt_max, float 0x3FA99999A0000000, float %dt1
  ret float %dt
}

define internal float @__rts_clock_last_frame_ms(ptr %clk) #0 {
entry:
  %p = getelementptr inbounds %rts_monotonic_clock_t, ptr %clk, i32 0, i32 3
  %v = load float, ptr %p, align 4
  %ok = fcmp ogt float %v, 0.0
  %r = select i1 %ok, float %v, float 0x4030AAAA00000000
  ret float %r
}

"#,
        );
    }

    fn is_pure_select_expr(expr: &Expr) -> bool {
        match expr {
            Expr::IntLit(_, _)
            | Expr::FloatLit(_, _)
            | Expr::BoolLit(_, _)
            | Expr::StringLit(_, _)
            | Expr::Ident(_, _) => true,
            Expr::Unary { expr: inner, .. } => Self::is_pure_select_expr(inner),
            Expr::Cast { expr: inner, .. } => Self::is_pure_select_expr(inner),
            Expr::Binary {
                left, op, right, ..
            } => {
                !matches!(op, BinaryOp::Div | BinaryOp::Rem)
                    && Self::is_pure_select_expr(left)
                    && Self::is_pure_select_expr(right)
            }
            _ => false,
        }
    }

    fn coerce_cast_scalar(
        out: &mut String,
        ctx: &mut LlvmLoweringCtx,
        val: &str,
        from_ty: &str,
        to_ty: &str,
        src_unsigned: bool,
        dst_unsigned: bool,
    ) -> String {
        if from_ty == to_ty {
            return val.to_string();
        }
        let is_from_int = matches!(from_ty, "i8" | "i16" | "i32" | "i64");
        let is_to_int = matches!(to_ty, "i8" | "i16" | "i32" | "i64");
        if is_from_int && is_to_int {
            let from_bits: u32 = from_ty[1..].parse().unwrap_or(32);
            let to_bits: u32 = to_ty[1..].parse().unwrap_or(32);
            if to_bits > from_bits && src_unsigned {
                let r = ctx.next_reg();
                out.push_str(&format!(
                    "  {} = zext {} {} to {}\n",
                    r, from_ty, val, to_ty
                ));
                return r;
            }
        }
        if is_from_int && (to_ty == "float" || to_ty == "double") && src_unsigned {
            let r = ctx.next_reg();
            out.push_str(&format!(
                "  {} = uitofp {} {} to {}\n",
                r, from_ty, val, to_ty
            ));
            return r;
        }
        if (from_ty == "float" || from_ty == "double") && is_to_int && dst_unsigned {
            let r = ctx.next_reg();
            out.push_str(&format!(
                "  {} = fptoui {} {} to {}\n",
                r, from_ty, val, to_ty
            ));
            return r;
        }
        Self::coerce_scalar(out, ctx, val, from_ty, to_ty)
    }

    fn is_unsigned_type_expr(ty: &TypeExpr) -> bool {
        match ty {
            TypeExpr::Primitive(p) => matches!(
                p,
                PrimitiveType::U8
                    | PrimitiveType::U16
                    | PrimitiveType::U32
                    | PrimitiveType::U64
                    | PrimitiveType::Usize
            ),
            TypeExpr::Array(inner, _) => Self::is_unsigned_type_expr(inner),
            TypeExpr::Capability(cap) => cap
                .slice_element_type()
                .as_ref()
                .map_or(false, Self::is_unsigned_type_expr),
            _ => false,
        }
    }

    fn is_expr_unsigned(expr: &Expr, ctx: &LlvmLoweringCtx) -> bool {
        match expr {
            Expr::Ident(name, _) => ctx.unsigned_vars.contains(name),
            Expr::Index { receiver, .. } => match receiver.as_ref() {
                Expr::Ident(name, _) => ctx.unsigned_vars.contains(name),
                Expr::FieldAccess {
                    receiver: rec2,
                    field,
                    ..
                } => {
                    let st_ty = Self::infer_llvm_expr_ty(rec2, ctx);
                    let st_name = st_ty
                        .trim_start_matches('%')
                        .trim_end_matches("_t")
                        .to_string();
                    ctx.unsigned_struct_fields.contains(&(st_name, field.clone()))
                }
                _ => false,
            },
            Expr::FieldAccess {
                receiver, field, ..
            } => {
                if let Expr::Index { receiver: col_rec, .. } = receiver.as_ref() {
                    if let Expr::Ident(col_name, _) = col_rec.as_ref() {
                        if let Some(st_name) = ctx.soa_columns.get(col_name) {
                            return ctx.unsigned_struct_fields.contains(&(st_name.clone(), field.clone()));
                        }
                    }
                }
                let st_ty = Self::infer_llvm_expr_ty(receiver, ctx);
                let st_name = st_ty
                    .trim_start_matches('%')
                    .trim_end_matches("_t")
                    .to_string();
                ctx.unsigned_struct_fields.contains(&(st_name, field.clone()))
            }
            Expr::StaticCall {
                namespace, func, ..
            } => {
                if (namespace == "mem" || namespace == "core.mem")
                    && matches!(
                        func.as_str(),
                        "addr_of"
                            | "slice_ptr"
                            | "f32_to_bits"
                            | "alloc_aligned"
                            | "str_len"
                            | "str_byte"
                    )
                {
                    return true;
                }
                if (namespace == "math" || namespace == "core.math") && func == "f32_to_bits" {
                    return true;
                }
                ctx.unsigned_fns.contains(func)
            }
            Expr::MethodCall { method, .. } => {
                if matches!(
                    method.as_str(),
                    "len"
                        | "capacity"
                        | "used_bytes"
                        | "capacity_bytes"
                        | "file_size"
                        | "read_text"
                        | "read_raw"
                        | "read_raw_slice"
                        | "list_dir"
                        | "mixer_mix_frame"
                        | "mixer_stream_update"
                        | "read_pcm"
                        | "native_handle"
                        | "local_port"
                        | "udp_last_peer_port"
                        | "byte_at"
                        | "in_u8"
                        | "in_u16"
                        | "in_u32"
                        | "read_u8_volatile"
                        | "read_u32_volatile"
                        | "read_u64_volatile"
                        | "read_cr2"
                        | "read_cr3"
                        | "rdtsc"
                        | "read_msr"
                        | "prepare_task_stack"
                        | "enter_user_mode"
                        | "proc_kstack_top"
                        | "prepare_user_frame"
                        | "run_user_frame"
                        | "syscall_frame_rsp"
                        | "atomic_cmpxchg_u64"
                        | "smp_mailbox_addr"
                        | "smp_ap_entry_addr"
                        | "current_cpu_id"
                        | "smp_ring3_cfg_addr"
                        | "current_root_phys"
                        | "read_phys_u64"
                        | "read_virt_u64"
                        | "read_virt_u8"
                        | "read_phys_u8"
                        | "write"
                        | "write_raw"
                        | "get_ticks"
                        | "get_pid"
                        | "call"
                        | "call_str"
                ) {
                    return true;
                }
                ctx.unsigned_fns.contains(method)
            }
            Expr::Cast { target_type, .. } => Self::is_unsigned_type_expr(target_type),
            Expr::Unary { expr: inner, .. } => Self::is_expr_unsigned(inner, ctx),
            Expr::Binary { left, right, .. } => {
                Self::is_expr_unsigned(left, ctx) || Self::is_expr_unsigned(right, ctx)
            }
            Expr::IfExpr {
                then_branch,
                else_branch,
                ..
            } => Self::is_expr_unsigned(then_branch, ctx) || Self::is_expr_unsigned(else_branch, ctx),
            _ => false,
        }
    }

    fn infer_llvm_expr_ty(expr: &Expr, ctx: &LlvmLoweringCtx) -> String {
        match expr {
            Expr::IntLit(_, _) => "i32".to_string(),
            Expr::FloatLit(_, _) => "float".to_string(),
            Expr::BoolLit(_, _) => "i1".to_string(),
            Expr::StringLit(_, _) => "ptr".to_string(),
            Expr::Ident(name, _) => {
                if let Some((_, ty)) = ctx.var_ptrs.get(name) {
                    return ty.clone();
                }
                if let Some((_, ty)) = ctx.param_vals.get(name) {
                    return ty.clone();
                }
                if let Some((_, ty)) = ctx.const_scalars.get(name) {
                    return ty.clone();
                }
                "i32".to_string()
            }
            Expr::Cast { target_type, .. } => Self::map_llvm_type(target_type),
            Expr::Unary { op, expr: inner, .. } => match op {
                UnaryOp::Not => "i1".to_string(),
                _ => Self::infer_llvm_expr_ty(inner, ctx),
            },
            Expr::Binary { left, op, right, .. } => match op {
                BinaryOp::Eq
                | BinaryOp::NotEq
                | BinaryOp::Lt
                | BinaryOp::LtEq
                | BinaryOp::Gt
                | BinaryOp::GtEq
                | BinaryOp::And
                | BinaryOp::Or => "i1".to_string(),
                _ => {
                    let lt = Self::infer_llvm_expr_ty(left, ctx);
                    let rt = Self::infer_llvm_expr_ty(right, ctx);
                    if lt == "double" || rt == "double" {
                        "double".to_string()
                    } else if lt == "float" || rt == "float" {
                        "float".to_string()
                    } else if lt == "i64" || rt == "i64" {
                        "i64".to_string()
                    } else {
                        lt
                    }
                }
            },
            Expr::IfExpr { then_branch, .. } => Self::infer_llvm_expr_ty(then_branch, ctx),
            Expr::StructInit { struct_name, .. } => format!("%{}_t", struct_name),
            Expr::StaticCall {
                namespace, func, ..
            } => {
                if namespace == "mem" || namespace == "core.mem" {
                    return match func.as_str() {
                        "f32_from_bits" => "float".to_string(),
                        "f32_to_bits" => "i32".to_string(),
                        "str_byte" => "i8".to_string(),
                        _ => "i64".to_string(),
                    };
                }
                if namespace == "math" || namespace == "core.math" {
                    return match func.as_str() {
                        "f32_to_bits" => "i32".to_string(),
                        _ => "float".to_string(),
                    };
                }
                if matches!(namespace.as_str(), "str64" | "str128" | "str256") {
                    return format!("%rts_{}_t", namespace);
                }
                if namespace == "self"
                    && matches!(func.as_str(), "vec2" | "vec3" | "vec4" | "quat")
                {
                    return format!("%rts_{}_t", func);
                }
                ctx.fn_return_types
                    .get(func)
                    .and_then(|o| o.clone())
                    .unwrap_or_else(|| "i32".to_string())
            }
            Expr::MethodCall {
                receiver, method, ..
            } => {
                if let Expr::Ident(r_name, _) = receiver.as_ref() {
                    if let Some(kind) = ctx.hw_caps.get(r_name) {
                        match (kind, method.as_str()) {
                            (
                                CapabilityKind::ScopedArena(_)
                                | CapabilityKind::ReadScopedArena(_),
                                "used_bytes" | "capacity_bytes",
                            ) => return "i64".to_string(),
                            (
                                CapabilityKind::WindowHost,
                                "open_fullscreen"
                                | "open_windowed"
                                | "open_headless"
                                | "poll_events"
                                | "is_smoke_test",
                            ) => return "i1".to_string(),
                            (CapabilityKind::WindowHost, "width" | "height") => {
                                return "i32".to_string()
                            }
                            (CapabilityKind::WindowHost, "native_handle") => {
                                return "i64".to_string()
                            }
                            (
                                CapabilityKind::InputDevice,
                                "is_key_down"
                                | "was_key_pressed"
                                | "mouse_left_down"
                                | "mouse_clicked"
                                | "mouse_right_down"
                                | "mouse_right_clicked"
                                | "gamepad_connected"
                                | "gamepad_aim_active"
                                | "gamepad_fire_down"
                                | "was_gamepad_pressed",
                            ) => return "i1".to_string(),
                            (
                                CapabilityKind::InputDevice,
                                "mouse_x"
                                | "mouse_y"
                                | "mouse_dx"
                                | "mouse_dy"
                                | "raw_mouse_dx"
                                | "raw_mouse_dy"
                                | "mouse_wheel_delta",
                            ) => return "i32".to_string(),
                            (
                                CapabilityKind::InputDevice,
                                "gamepad_move_x"
                                | "gamepad_move_y"
                                | "gamepad_aim_x"
                                | "gamepad_aim_y"
                                | "gamepad_left_trigger"
                                | "gamepad_right_trigger",
                            ) => return "float".to_string(),
                            (
                                CapabilityKind::FileSystem,
                                "create_dir"
                                | "write_text"
                                | "write_struct"
                                | "read_struct"
                                | "write_raw"
                                | "exists"
                                | "write_raw_slice"
                                | "write_raw_len"
                                | "load_image_rgba",
                            ) => return "i1".to_string(),
                            (
                                CapabilityKind::FileSystem,
                                "read_raw"
                                | "file_size"
                                | "read_text"
                                | "read_raw_slice"
                                | "list_dir",
                            ) => return "i64".to_string(),
                            (
                                CapabilityKind::AudioDevice,
                                "write_synth_wav"
                                | "mixer_init"
                                | "mixer_load_wav"
                                | "mixer_submit_pcm",
                            ) => return "i1".to_string(),
                            (CapabilityKind::AudioDevice, "mixer_play" | "mixer_stream_open") => {
                                return "i32".to_string()
                            }
                            (CapabilityKind::AudioDevice, "mixer_mix_frame" | "mixer_stream_update") => {
                                return "i64".to_string()
                            }
                            (CapabilityKind::AudioInput, "open" | "is_muted") => {
                                return "i1".to_string()
                            }
                            (CapabilityKind::AudioInput, "read_pcm") => return "i64".to_string(),
                            (
                                CapabilityKind::Network,
                                "udp_bind"
                                | "udp_send_to"
                                | "udp_send_to_len"
                                | "udp_recv_from"
                                | "udp_recv_from_peer"
                                | "tcp_connect"
                                | "tcp_listen"
                                | "tcp_accept"
                                | "tcp_send"
                                | "tcp_send_len"
                                | "tcp_recv",
                            ) => return "i32".to_string(),
                            (
                                CapabilityKind::Network,
                                "local_port" | "udp_last_peer_port",
                            ) => return "i16".to_string(),
                            (CapabilityKind::Clock, "tick_frame_fps" | "last_frame_ms") => {
                                return "float".to_string()
                            }
                            (CapabilityKind::PortIO, "in_u8") => return "i8".to_string(),
                            (CapabilityKind::PortIO, "in_u16") => return "i16".to_string(),
                            (CapabilityKind::PortIO, "in_u32") => return "i32".to_string(),
                            (CapabilityKind::MmioRegion, "read_u8_volatile") => {
                                return "i8".to_string()
                            }
                            (CapabilityKind::MmioRegion, "read_u32_volatile") => {
                                return "i32".to_string()
                            }
                            (CapabilityKind::MmioRegion, "read_u64_volatile") => {
                                return "i64".to_string()
                            }
                            (
                                CapabilityKind::CpuControl,
                                "read_cr2"
                                | "read_cr3"
                                | "rdtsc"
                                | "read_msr"
                                | "prepare_task_stack"
                                | "enter_user_mode"
                                | "proc_kstack_top"
                                | "prepare_user_frame"
                                | "run_user_frame"
                                | "syscall_frame_rsp"
                                | "atomic_cmpxchg_u64"
                                | "smp_mailbox_addr"
                                | "smp_ap_entry_addr"
                                | "current_cpu_id"
                                | "smp_ring3_cfg_addr",
                            ) => return "i64".to_string(),
                            (
                                CapabilityKind::PageTableRoot,
                                "current_root_phys"
                                | "read_cr3"
                                | "read_phys_u64"
                                | "read_virt_u64",
                            ) => {
                                return "i64".to_string()
                            }
                            (CapabilityKind::PageTableRoot, "read_virt_u8" | "read_phys_u8") => {
                                return "i8".to_string()
                            }
                            (
                                CapabilityKind::UserSyscall,
                                "write" | "write_raw" | "get_ticks" | "get_pid" | "call" | "call_str",
                            ) => {
                                return "i64".to_string()
                            }
                            _ => {}
                        }
                    }
                }
                let rec_ty = Self::infer_llvm_expr_ty(receiver, ctx);
                if Self::fixed_str_cap_from_ll_ty(&rec_ty).is_some() {
                    match method.as_str() {
                        "len" | "capacity" => return "i64".to_string(),
                        "as_str" => return "ptr".to_string(),
                        _ => {}
                    }
                }
                if method == "len" {
                    return "i64".to_string();
                }
                if method == "byte_at" {
                    return "i8".to_string();
                }
                ctx.fn_return_types
                    .get(method)
                    .and_then(|o| o.clone())
                    .unwrap_or_else(|| "i32".to_string())
            }
            Expr::Index { receiver, .. } => {
                if let Expr::Ident(name, _) = receiver.as_ref() {
                    if let Some(elem_ty) = ctx.slice_elems.get(name) {
                        return elem_ty.clone();
                    }
                    if let Some((_, arr_ty)) =
                        ctx.var_ptrs.get(name).or_else(|| ctx.const_arrays.get(name))
                    {
                        if arr_ty.starts_with('[') && arr_ty.ends_with(']') {
                            if let Some((_, elem_ty)) = arr_ty[1..arr_ty.len() - 1].split_once(" x ")
                            {
                                return elem_ty.to_string();
                            }
                        }
                    }
                }
                if let Expr::FieldAccess {
                    receiver: rec2,
                    field,
                    ..
                } = receiver.as_ref()
                {
                    let rec_ty = Self::infer_llvm_expr_ty(rec2, ctx);
                    if rec_ty.starts_with('%') && rec_ty.ends_with("_t") {
                        let s_name = &rec_ty[1..rec_ty.len() - 2];
                        if let Some(elem_ty) = ctx
                            .struct_field_slice_elems
                            .get(&(s_name.to_string(), field.clone()))
                        {
                            return elem_ty.clone();
                        }
                    }
                }
                "i32".to_string()
            }
            Expr::EnumConstructor {
                enum_name,
                variant,
                payload: None,
                ..
            } => {
                if let Some(en) = enum_name {
                    let qualified = format!("{}__{}", en, variant);
                    if let Some((_, t)) = ctx.const_scalars.get(&qualified) {
                        return t.clone();
                    }
                }
                ctx.const_scalars
                    .get(variant)
                    .map(|(_, t)| t.clone())
                    .unwrap_or_else(|| "i32".to_string())
            }
            Expr::FieldAccess {
                receiver, field, ..
            } => {
                if let Expr::Index {
                    receiver: col_expr,
                    ..
                } = receiver.as_ref()
                {
                    if let Expr::Ident(col_name, _) = col_expr.as_ref() {
                        if let Some(comp_name) = ctx.soa_columns.get(col_name) {
                            if let Some(f_ty) = ctx
                                .component_soa_field_types
                                .get(&(comp_name.clone(), field.clone()))
                            {
                                return f_ty.clone();
                            }
                        }
                    }
                }
                let rec_ty = Self::infer_llvm_expr_ty(receiver, ctx);
                if rec_ty.starts_with('%') && rec_ty.ends_with("_t") {
                    let s_name = &rec_ty[1..rec_ty.len() - 2];
                    if let Some((_, f_ty)) = ctx
                        .struct_field_indices
                        .get(&(s_name.to_string(), field.clone()))
                    {
                        return f_ty.clone();
                    }
                }
                "i32".to_string()
            }
            _ => "i32".to_string(),
        }
    }

    fn fold_const_expr(expr: &Expr, known: &HashMap<String, Expr>) -> Expr {
        match expr {
            Expr::Ident(name, _) => known.get(name).cloned().unwrap_or_else(|| expr.clone()),
            Expr::Unary { op, expr: inner, span } => {
                let r = Self::fold_const_expr(inner, known);
                match (op, &r) {
                    (UnaryOp::Neg, Expr::FloatLit(v, _)) => Expr::FloatLit(-v, span.clone()),
                    (UnaryOp::Not, Expr::BoolLit(b, _)) => Expr::BoolLit(!b, span.clone()),
                    _ => Expr::Unary {
                        op: op.clone(),
                        expr: Box::new(r),
                        span: span.clone(),
                    },
                }
            }
            Expr::Binary {
                left,
                op,
                right,
                span,
            } => {
                let l = Self::fold_const_expr(left, known);
                let r = Self::fold_const_expr(right, known);
                if let (Expr::IntLit(a, _), Expr::IntLit(b, _)) = (&l, &r) {
                    match op {
                        BinaryOp::Add => return Expr::IntLit(a.wrapping_add(*b), span.clone()),
                        BinaryOp::Sub => return Expr::IntLit(a.wrapping_sub(*b), span.clone()),
                        BinaryOp::Mul => return Expr::IntLit(a.wrapping_mul(*b), span.clone()),
                        BinaryOp::Div if *b != 0 => return Expr::IntLit(a / b, span.clone()),
                        BinaryOp::Rem if *b != 0 => return Expr::IntLit(a % b, span.clone()),
                        BinaryOp::BitAnd => return Expr::IntLit(a & b, span.clone()),
                        BinaryOp::BitOr => return Expr::IntLit(a | b, span.clone()),
                        BinaryOp::BitXor => return Expr::IntLit(a ^ b, span.clone()),
                        BinaryOp::Shl => return Expr::IntLit(a.wrapping_shl(*b as u32), span.clone()),
                        BinaryOp::Shr => return Expr::IntLit(a.wrapping_shr(*b as u32), span.clone()),
                        BinaryOp::Eq => return Expr::BoolLit(a == b, span.clone()),
                        BinaryOp::NotEq => return Expr::BoolLit(a != b, span.clone()),
                        BinaryOp::Lt => return Expr::BoolLit(a < b, span.clone()),
                        BinaryOp::LtEq => return Expr::BoolLit(a <= b, span.clone()),
                        BinaryOp::Gt => return Expr::BoolLit(a > b, span.clone()),
                        BinaryOp::GtEq => return Expr::BoolLit(a >= b, span.clone()),
                        _ => {}
                    }
                }
                Expr::Binary {
                    left: Box::new(l),
                    op: op.clone(),
                    right: Box::new(r),
                    span: span.clone(),
                }
            }
            Expr::Cast {
                expr: inner,
                target_type,
                span,
            } => Expr::Cast {
                expr: Box::new(Self::fold_const_expr(inner, known)),
                target_type: target_type.clone(),
                span: span.clone(),
            },
            _ => expr.clone(),
        }
    }

    fn eval_const_llvm_lit(expr: &Expr, target_ll_ty: &str, known: &HashMap<String, Expr>) -> String {
        let folded = Self::fold_const_expr(expr, known);
        match folded {
            Expr::IntLit(v, _) => {
                if target_ll_ty == "float" || target_ll_ty == "double" {
                    Self::format_llvm_float(v as f64, target_ll_ty)
                } else {
                    v.to_string()
                }
            }
            Expr::FloatLit(v, _) => Self::format_llvm_float(v, target_ll_ty),
            Expr::BoolLit(b, _) => if b { "1" } else { "0" }.to_string(),
            Expr::Unary {
                op: UnaryOp::Neg,
                expr: inner,
                ..
            } => {
                if let Expr::IntLit(v, _) = inner.as_ref() {
                    if target_ll_ty == "float" || target_ll_ty == "double" {
                        Self::format_llvm_float(-(*v as f64), target_ll_ty)
                    } else {
                        format!("-{}", v)
                    }
                } else {
                    "0".to_string()
                }
            }
            Expr::Unary {
                op: UnaryOp::BitNot,
                expr: inner,
                ..
            } => {
                if let Expr::IntLit(v, _) = inner.as_ref() {
                    let res: i64 = match target_ll_ty {
                        "i8" => !(*v as i8) as i64,
                        "i16" => !(*v as i16) as i64,
                        "i64" => !(*v as i64),
                        _ => !(*v as i32) as i64,
                    };
                    res.to_string()
                } else {
                    "0".to_string()
                }
            }
            Expr::Cast { expr: inner, .. } => {
                Self::eval_const_llvm_lit(&inner, target_ll_ty, known)
            }
            _ => {
                if target_ll_ty == "float" || target_ll_ty == "double" {
                    "0.0".to_string()
                } else {
                    "0".to_string()
                }
            }
        }
    }
}
