/// Exportador oficial da gramática GBNF (GGML BNF) da linguagem RustTS (`.rts`).
/// Projetado para Constrained Decoding em motores LLM (`llama.cpp`, `vLLM`, `Structured Outputs`),
/// tornando erros sintáticos matematicamente impossíveis (0% Syntax Hallucination Rate).
pub fn export_rustts_gbnf() -> &'static str {
    r#"# ==============================================================================
# RustTS (.rts) Official Formal Grammar for Constrained LLM Decoding (GBNF)
# Compiler: rtsc 2.5.0-rts | Specification: README.md / MANUAL_TIPOS_RUSTTS.md (One Canonical Way)
# ==============================================================================

root            ::= ws module-decl? (import-decl)* (item ws)*

module-decl     ::= "module" ws1 module-path ws ";" ws
import-decl     ::= "import" ws1 module-path ws ";" ws
module-path     ::= ident ("." ident)*

item            ::= attribute-list (const-decl | struct-decl | enum-decl | extern-fn-decl | impl-decl | fn-decl)
const-decl      ::= ("pub" ws1)? "const" ws1 ident ws ":" ws type-expr ws "=" ws expr ws ";"
extern-fn-decl  ::= ("pub" ws1)? "extern" (ws1 string-lit)? ws1 "fn" ws1 ident ws "(" ws param-list? ws ")" (ws "->" ws type-expr)? ws ";"
impl-decl       ::= "impl" ws1 ident ws "{" ws (attribute-list fn-decl ws)* "}"

attribute-list  ::= (attribute ws)*
attribute       ::= "@component"
                  | "@gpu_kernel" (ws "(" ws gpu-kernel-arg (ws "," ws gpu-kernel-arg)* ws ")")?
                  | "@vertex_shader"
                  | "@fragment_shader"
                  | "@shader_shared"
                  | "@repr_c"
                  | "@view"
                  | "@sealed_sig"
                  | "@open_sig"
                  | "@system" ws "(" ws "stage" ws "=" ws string-lit ws ")"
                  | "@parallel_system" ws "(" ws "stage" ws "=" ws string-lit ws ")"
                  | "@unreal_actor" ws "(" ws "replicate" ws "=" ws bool-lit ws "," ws "category" ws "=" ws string-lit ws ")"
                  | "@unreal_impl" ws "(" ws ident ws ")"
                  | "@uproperty" ws "(" ws ident (ws "," ws ident)* ws ")"
                  | "@godot_node" (ws "(" ws "base" ws "=" ws string-lit (ws "," ws "category" ws "=" ws string-lit)? ws ")")?
                  | "@godot_impl" ws "(" ws ident ws ")"
                  | "@gdexport" (ws "(" ws "hint" ws "=" ws string-lit (ws "," ws "hint_string" ws "=" ws string-lit)? ws ")")?
                  | "@route" ws "(" ws string-lit ws "," ws string-lit ws ")"
                  | "@kernel_entry"
                  | "@panic_handler"
                  | "@link_section" ws "(" ws string-lit ws ")"
                  | "@interrupt_handler" (ws "(" ws ("vector" ws "=" ws)? (hex-lit | int-lit) ws ")")?
                  | "@align" ws "(" ws (int-lit | hex-lit) ws ")"
gpu-kernel-arg  ::= "dim" ws "=" ws int-lit
                  | "workgroup" ws "=" ws "[" ws int-lit (ws "," ws int-lit)* ws "]"

struct-decl     ::= "struct" ws1 ident ws "{" ws (struct-field ws)* "}"
struct-field    ::= attribute-list ident ws ":" ws type-expr ws ","?

enum-decl       ::= "enum" ws1 ident ws "{" ws (enum-variant ws)* "}"
enum-variant    ::= ident (ws "(" ws type-expr ws ")")? ws ","?

fn-decl         ::= ("pub" ws1)? "fn" ws1 ident ws "(" ws param-list? ws ")" (ws "->" ws type-expr)? ws block
param-list      ::= param (ws "," ws param)* ws ","?
param           ::= ident ws ":" ws ("cap" ws1 capability-spec | ("inout" ws1)? type-expr)

capability-spec ::= cap-domain (ws "<" ws (type-expr | ident | hex-lit | int-lit) ws ">")?
cap-domain      ::= "I2CBus" | "I2CRead" | "I2CPort" | "PWMPin" | "PWMWrite"
                  | "GPIOPin" | "SPIBus" | "DMAChannel" | "Interrupt"
                  | "MonotonicClock" | "TimeStep"
                  | "ReadColumn" | "MutColumn" | "ReadSlice" | "MutSlice" | "Read" | "Mut"
                  | "StaticArena" | "LevelArena" | "SessionArena" | "FrameArena" | "RequestArena" | "TaskArena"
                  | "ReadFrameArena" | "ReadRequestArena" | "ReadTaskArena"
                  | "NetSocket" | "NetworkSocket" | "TcpSocket" | "UdpTick" | "HttpRoute"
                  | "SqlRead" | "SqlWrite"
                  | "GpuQueue" | "WebGpuDevice" | "CanvasContext" | "AudioBuffer"
                  | "WindowHost" | "InputDevice" | "FileSystem" | "AudioDevice" | "AudioInput"
                  | "PortIO" | "MmioRegion" | "CpuControl" | "InterruptTable" | "PageTableRoot" | "Framebuffer"

type-expr       ::= primitive-type
                  | math-type
                  | "[" ws type-expr ws ";" ws int-lit ws "]"
                  | "Option" ws "<" ws type-expr ws ">"
                  | "Result" ws "<" ws type-expr ws "," ws type-expr ws ">"
                  | "Handle" ws "<" ws type-expr ws ">"
                  | ident (ws "<" ws type-expr (ws "," ws type-expr)* ws ">")?

primitive-type  ::= "i8" | "i16" | "i32" | "i64"
                  | "u8" | "u16" | "u32" | "u64" | "usize"
                  | "f32" | "f64" | "fix32" | "bool" | "str" | "str64" | "str128" | "str256"
                  | "int8" | "int16" | "int32" | "int64"
                  | "uint8" | "uint16" | "uint32" | "uint64"
                  | "sbyte" | "short" | "int" | "long"
                  | "byte" | "ushort" | "uint" | "ulong"
                  | "size_t" | "uintptr"
                  | "float32" | "float64" | "float" | "double" | "number"
                  | "fixed32" | "boolean" | "string"

math-type       ::= "vec2" | "vec3" | "vec4" | "quat" | "mat3" | "mat4"

block           ::= "{" ws (stmt ws)* "}"

stmt            ::= let-stmt
                  | return-stmt
                  | if-stmt
                  | match-stmt
                  | for-stmt
                  | while-stmt
                  | "break" ws ";"
                  | "continue" ws ";"
                  | assign-or-expr-stmt

let-stmt        ::= "let" ws1 ("mut" ws1)? ident (ws ":" ws ("cap" ws1 capability-spec | type-expr))? ws "=" ws expr ws ";"
return-stmt     ::= "return" (ws1 expr)? ws ";"
if-stmt         ::= "if" ws1 expr ws block (ws "else" ws (if-stmt | block))?
match-stmt      ::= "match" ws1 expr ws "{" ws (match-arm ws)* "}"
match-arm       ::= match-pattern ws "=>" ws (block | stmt) (ws ",")?
match-pattern   ::= "_"
                  | ("Ok" | "Err" | "Some") ws "(" ws ident ws ")"
                  | "None"
                  | ident ("::" ident)? (ws "(" ws ident ws ")")?
for-stmt        ::= "for" ws1 ident ws1 "in" ws1 expr ws ".." ws expr ws block
while-stmt      ::= "while" ws1 expr ws block
assign-op       ::= "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>="
assign-or-expr-stmt ::= expr (ws assign-op ws expr)? ws ";"

expr            ::= unary-expr (ws binary-op ws unary-expr)*
unary-expr      ::= (unary-op ws)* postfix-expr
unary-op        ::= "-" | "!" | "~"
postfix-expr    ::= primary-expr (postfix-op)*
postfix-op      ::= "." ident (ws "(" ws arg-list? ws ")")?
                  | "[" ws expr ws "]"
                  | "?"
                  | ws1 "as" ws1 type-expr

if-expr         ::= "if" ws1 expr ws "{" ws expr ws "}" ws "else" ws (if-expr | "{" ws expr ws "}")
primary-expr    ::= "|" ws ident ws "|" ws expr
                  | if-expr
                  | float-lit
                  | hex-lit
                  | int-lit
                  | bool-lit
                  | string-lit
                  | ("Ok" | "Err" | "Some") ws "(" ws expr ws ")"
                  | "None"
                  | ident "::" ident (ws "(" ws arg-list? ws ")")?
                  | ident ws "{" ws field-init-list? ws "}"
                  | ident (ws "(" ws arg-list? ws ")")?
                  | "[" ws (expr (ws "," ws expr)*)? ws "]"
                  | "(" ws expr ws ")"

arg-list        ::= call-arg (ws "," ws call-arg)*
call-arg        ::= ("inout" ws1)? expr
field-init-list ::= field-init (ws "," ws field-init)* ws ","?
field-init      ::= ident ws ":" ws expr

binary-op       ::= "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^" | "<<" | ">>" | "==" | "!=" | "<=" | ">=" | "<" | ">" | "&&" | "||"

ident           ::= [a-zA-Z_] [a-zA-Z0-9_]*
hex-lit         ::= "0x" [0-9a-fA-F_]+
float-lit       ::= [0-9]+ "." [0-9]+
int-lit         ::= [0-9]+
bool-lit        ::= "true" | "false"
string-lit      ::= "\"" [^"\\]* "\""

ws              ::= ([ \t\r\n] | "//" [^\n]* "\n")*
ws1             ::= ([ \t\r\n] | "//" [^\n]* "\n")+
"#
}
