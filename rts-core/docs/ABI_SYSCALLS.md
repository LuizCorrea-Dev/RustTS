# `rts-os` Syscall & IPC ABI Specification (`v1.5.0-rts`)

Esta especificação congela a interface binária (ABI) entre o microkernel **`rts-core`** (Ring 0) e todos os servidores/aplicativos em espaço de usuário **`rts-os`** (Ring 3). A fonte única de verdade no kernel está em [constants.rts](../kernel/abi/constants.rts).

---

## 1. Convenção de Registradores (`SYSCALL` / `SYSRETQ`)

| Registrador | Direção | Uso |
| :--- | :--- | :--- |
| `RAX` | Entrada / Saída | Número da syscall (`nr`) na entrada; valor de retorno (ou código de erro) na saída |
| `RDI` | Entrada | Argumento 0 (`a0`) |
| `RSI` | Entrada | Argumento 1 (`a1`) |
| `RDX` | Entrada | Argumento 2 (`a2`) |
| `RCX` | Hardware | RIP de retorno salvo pela CPU (validado como canônico antes de `sysretq`) |
| `R11` | Hardware | RFLAGS salvo pela CPU |
| `RSP` | Hardware | Salvo em `%gs:8` (Per-CPU) e trocado para a pilha de kernel do núcleo (`%gs:0`) |

### Códigos de Erro Padronizados

| Constante | Valor (`u64`) | Signed | Significado |
| :--- | :--- | :--- | :--- |
| `ABI_ERR_GENERIC` | `0xFFFFFFFFFFFFFFFF` | `-1` | Erro genérico / recurso indisponível / argumento inválido |
| `CAP_EACCES` | `0xFFFFFFFFFFFFFFF3` | `-13` | Capacidade ausente, tipo incompatível ou direito insuficiente na CSpace |
| `ABI_EFAULT` | `0xFFFFFFFFFFFFFFF2` | `-14` | Endereço `RCX` não-canônico bloqueado antes do `SYSRETQ` |

---

## 2. Modelo de Capacidades (Runtime CSpace — Zero Ambient Authority)

Cada processo possui uma tabela CSpace isolada de **24 slots (`0..23`)**. Nenhuma syscall privilegiada aceita recursos globais sem um *handle* válido na CSpace do chamador.

### Tipos de Capacidade (`CAP_*`)

| ID | Constante | Recurso Protegido |
| :--- | :--- | :--- |
| `0` | `CAP_NONE` | Slot vazio |
| `1` | `CAP_CONSOLE` | Escrita/leitura de console (UART COM1 + `fb_console`) |
| `2` | `CAP_RAMFS` | Leitura de arquivos no `initrd.tar` (USTAR) |
| `3` | `CAP_PROC_SPAWN` | Criação (`SYS_SPAWN`/`SYS_SPAWN_SHM`) e espera (`SYS_WAIT`) de processos filhos |
| `4` | `CAP_IPC_ENDPOINT` | Canal IPC (`object_id = 0..15`) |
| `5` | `CAP_BLK_DEVICE` | Acesso ao dispositivo de bloco (VirtIO-Blk PCI ou AHCI SATA Porta 1+) |
| `6` | `CAP_NET_DEVICE` | Acesso L2 bruto (TX/RX Ethernet + MAC) à NIC ativa (VirtIO-Net Legacy ou Intel e1000) |
| `7` | `CAP_SHM` | Região de Memória Compartilhada (`object_id = 0..7`) |
| `8` | `CAP_FRAMEBUFFER` | Posse exclusiva do GOP Framebuffer + leitura do mouse PS/2 |
| `9` | `CAP_FACTORY` | Criação dinâmica de canais IPC (`SYS_IPC_CREATE`) e regiões SHM (`SYS_SHM_CREATE`) |

### Máscaras de Direitos (`RIGHT_*`) e Delegação (`GRANT_*`)

- `RIGHT_WRITE = 1` / `RIGHT_SPAWN = 1` / `RIGHT_SEND = 1`
- `RIGHT_READ = 2` / `RIGHT_RECV = 2`
- `GRANT_CONSOLE_WRITE = 1`, `GRANT_IPC0_SEND = 2`, `GRANT_RAMFS_READ = 4`, `GRANT_BLK_READ = 8`, `GRANT_FSD_SERVER = 16`, `GRANT_NETD_SERVER = 32`, `GRANT_WM_SERVER = 64`

---

## 3. Tabela Completa de Syscalls (`1..10`, `14`, `20..42`, `60`)

> **Nota de limpeza ABI:** As syscalls legadas `11..13` e `15..19` (protótipos de bloco/rede anteriores ao SHM zero-copy) foram **removidas** da ABI congelada.

| Nr | Nome | `a0` | `a1` | `a2` | Capacidade Exigida | Retorno |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `1` | `SYS_WRITE` | `buf_va` | `len` (≤ 4096) | `con_cap` | `CAP_CONSOLE (W)` | Bytes escritos ou `0` / `CAP_EACCES` |
| `2` | `SYS_GET_TICKS` | `0` | `0` | `0` | Nenhuma | Ticks PIT (100 Hz) |
| `3` | `SYS_GET_PID` | `0` | `0` | `0` | Nenhuma | PID do processo chamador |
| `4` | `SYS_READ_CHAR` | `blocking` (`0/1`) | `con_cap` | `0` | `CAP_CONSOLE (R)` | Byte ASCII ou `0` |
| `5` | `SYS_SPAWN` | `name_va` | `name_len` | `(spawn_cap<<32)\|grant` | `CAP_PROC_SPAWN (1)` | `child_pid` ou `-1` |
| `6` | `SYS_WAIT` | `child_pid` | `spawn_cap` | `0` | `CAP_PROC_SPAWN (1)` | `exit_code` do filho |
| `7` | `SYS_IPC_SEND` | `ep_cap` | `payload` | `0` | `CAP_IPC_ENDPOINT (SEND)` | `1` (ok) ou `0` |
| `8` | `SYS_IPC_RECV` | `ep_cap` | `0` | `0` | `CAP_IPC_ENDPOINT (RECV)` | `payload` (bloqueia se fila vazia) |
| `9` | `SYS_LIST_FILES` | `ramfs_cap` | `0` | `0` | `CAP_RAMFS (R)` | Quantidade de arquivos no RAMFS |
| `10` | `SYS_CAT_FILE` | `name_va` | `name_len` | `ramfs_cap` | `CAP_RAMFS (R)` | `1` (ok) ou `0` |
| `14` | `SYS_CAP_INSPECT` | `0` | `0` | `0` | Nenhuma | Imprime CSpace do processo chamador |
| `20` | `SYS_SHM_MAP` | `shm_cap` | `target_va` | `0` | `CAP_SHM (R)` | Tamanho em bytes mapeados (com bit 9 `PTE_OS_FOREIGN`) |
| `21` | `SYS_BLK_READ_SHM` | `blk_cap` | `sector` | `(shm_cap<<32)\|shm_off` | `CAP_BLK_DEVICE (R)` + `CAP_SHM (W)` | `1` (ok) ou `0` |
| `22` | `SYS_BLK_WRITE_SHM` | `blk_cap` | `sector` | `(shm_cap<<32)\|shm_off` | `CAP_BLK_DEVICE (W)` + `CAP_SHM (R)` | `1` (ok) ou `0` |
| `23` | `SYS_SPAWN_SHM` | `spawn_cap` | `shm_cap` | `(elf_size<<32)\|grant` | `CAP_PROC_SPAWN` + `CAP_SHM (R)` | `child_pid` ou `-1` |
| `24` | `SYS_NET_GET_MAC` | `net_cap` | `0` | `0` | `CAP_NET_DEVICE (R)` | MAC 48-bit empacotado em `u64` |
| `25` | `SYS_NET_TX_SHM` | `net_cap` | `shm_cap` | `frame_len` (≤ 1514) | `CAP_NET_DEVICE (W)` + `CAP_SHM (R)` | `1` (ok) ou `0` |
| `26` | `SYS_NET_RX_SHM` | `net_cap` | `shm_cap` | `0` | `CAP_NET_DEVICE (R)` + `CAP_SHM (W)` | Bytes recebidos (gravados em `shm + 2048`) |
| `27` | `SYS_FB_MAP` | `fb_cap` | `target_va` | `0` | `CAP_FRAMEBUFFER (W)` | `(width<<40)\|(height<<20)\|pitch` (até 16 MiB / 4096 págs, ativa `wm_exclusive=1`) |
| `28` | `SYS_SEED_RAMFS_TO_SHM` | `name_va` | `name_len` | `(fs_cap<<32)\|shm_cap` | `CAP_RAMFS (R)` + `CAP_SHM (W)` | Tamanho em bytes copiados para SHM |
| `29` | `SYS_MMAP` | `va` (`0`=auto) | `num_pages` (`1..16`) | `(factory_cap<<32)\|prot` | `CAP_FACTORY (W)` | VA mapeado ou `0`/`CAP_EACCES` (cota máx. 256 págs = 1 MiB; `prot`: `0=RW`, `1=RO`, `2=RX`; rejeita `PTE_PRESENT`/overflow) |
| `30` | `SYS_IPC_CREATE` | `factory_cap` | `0` | `0` | `CAP_FACTORY (W)` | Novo handle `CAP_IPC_ENDPOINT` na CSpace |
| `31` | `SYS_SHM_CREATE` | `factory_cap` | `num_pages` (`1..16`) | `0` | `CAP_FACTORY (W)` | Novo handle `CAP_SHM` na CSpace |
| `32` | `SYS_IPC_SEND_CAP` | `ep_cap` | `payload48` | `(src_cap<<32)\|mask` | `CAP_IPC_ENDPOINT (SEND)` + `src_cap` | `1` (ok) ou `-1` se `(payload>>48) != 0` (sem truncamento silencioso) |
| `33` | `SYS_IPC_RECV_CAP` | `ep_cap` | `0` | `0` | `CAP_IPC_ENDPOINT (RECV)` | `(new_handle<<48)\|payload48` |
| `34` | `SYS_MOUSE_GET` | `fb_cap` | `0` | `0` | `CAP_FRAMEBUFFER (W)` | `(buttons<<48)\|(y<<24)\|x` |
| `35` | `SYS_GET_CPU` | `0` | `0` | `0` | Nenhuma | ID físico do núcleo SMP (`0` = BSP, `1` = AP #1) |
| `36` | `SYS_IPC_TRY_RECV` | `ep_cap` | `0` | `0` | `CAP_IPC_ENDPOINT (RECV)` | `payload` ou `0` se fila vazia (não-bloqueante; usado por `rts-wm.elf`) |
| `37` | `SYS_YIELD` | `0` | `0` | `0` | Nenhuma | `0` (cede sem `hlt` se houver outro `PROC_RUNNABLE` ainda não cedido; executa `sti; hlt; cli` apenas após rodada ociosa completa) |
| `38` | `SYS_NET_STATUS` | `0` | `0` | `0` | Nenhuma | `0` (offline), `(1<<48)\|mac48` (VirtIO-Net) ou `(2<<48)\|mac48` (Intel e1000) |
| `39` | `SYS_NET_INFO` | `field` (`0..6`) | `0` | `0` | Nenhuma | Telemetria NIC (`0`: `kind(1=VirtIO,2=e1000)\|(bar0_or_devid<<16)\|(rx_qsz<<32)\|(tx_qsz<<48)`; `1`: tx_pkts; `2`: rx_pkts; `3`: tx_bytes; `4`: rx_bytes; `5`: mac48; `6`: mmio/io_base) |
| `40` | `SYS_BLK_FLUSH` | `blk_cap` | `0` | `0` | `CAP_BLK_DEVICE (W)` | `1` (cache flushed via AHCI `FLUSH CACHE EXT` / VirtIO-Blk) ou `0` |
| `41` | `SYS_BLK_INFO` | `field` (`0..4`) | `0` | `0` | Nenhuma | Telemetria do disco (`0`: `0`=none, `1`=VirtIO-Blk, `2\|(port<<8)`=AHCI; `1`: sectors; `2`: reads; `3`: writes; `4`: flushes) |
| `42` | `SYS_KBD_SET_LAYOUT` | `layout` (`0`=US, `1`=PT-PT, `2`=consultar) | `0` | `0` | Nenhuma | Layout ativo (`0`=US ANSI, `1`=PT-PT ISO 105) |
| `60` | `SYS_EXIT` | `exit_code` | `0` | `0` | Nenhuma | Não retorna (libera `wm_exclusive`, troca CR3 e acorda `SYS_WAIT`) |

---

## 4. Contrato de Memória Virtual (Ring 3)

| Faixa Virtual | Uso | Flags PTE |
| :--- | :--- | :--- |
| `0x00400000 .. 0x004FFFFF` | Segmentos `PT_LOAD` de binários ELF64 (W^X estrito) | `USER_RX`, `USER_RO`, `USER_RW` |
| `0x00500000 .. 0x005FFFFF` | Regiões SHM mapeadas (`shm0`, `shm1`, `dl_shm @ 0x00520000`) | `USER_RW \| PTE_OS_FOREIGN` (bit 9) |
| `0x007FE000` | Página guarda não-mapeada da pilha ELF64 | Não-presente |
| `0x007FF000 .. 0x00800FFF` | Pilha de usuário de 8 KiB (`ELF_STACK_TOP = 0x00800FF0`) | `USER_RW` |
| `0x01000000 .. 0x017FFFFF` | Alocação dinâmica automática (`SYS_MMAP(0, pages)`, cota máx. 1 MiB) | `USER_RW` / `USER_RO` / `USER_RX` (W^X) |
| `0x02000000 .. 0x02FFFFFF` | Framebuffer GOP completo (até 16 MiB / 4096 págs — `1280×800`, `1920×1080`, `2560×1440`) | `USER_RW \| PTE_OS_FOREIGN` (bit 9) |
| `0xFFFF800000000000+` | Higher-half do kernel + HHDM (invisível/inacessível em Ring 3) | `PTE_USER = 0` |

> **Regra de ouro (`PTE_OS_FOREIGN`, bit 9):** `vmm_free_user_pml4` libera automaticamente todos os frames privados de um processo ao encerrar, mas **nunca** chama `pmm_free_frame` em páginas marcadas com bit 9 (SHM e GOP MMIO).

---

## 5. Opcodes IPC dos Servidores Ring 3

- **`fsd.elf` (canais `1` req / `2` rep, SHM `0` 64 KiB — RTSFS v3):**
  - `FS_OP_FORMAT (1)`, `FS_OP_WRITE_SHM (2)`, `FS_OP_LS (3)`, `FS_OP_CAT (4)`, `FS_OP_RM (5)`, `FS_OP_SHUTDOWN (6)`, `FS_OP_LOAD_SHM (7)`, `FS_OP_SYNC (8)` (`SYS_BLK_FLUSH`), `FS_OP_STAT (9)` (carrega tabela/superbloco em SHM0 e retorna contagem de entradas), `FS_OP_MKDIR (10)`, `FS_OP_RMDIR (11)`.
  - **Códigos de erro padronizados em `CAP_REP`:** `FS_ERR_EXISTS` (`0xFFFFFFFFFFFFFF01`), `FS_ERR_FULL` (`0xFFFFFFFFFFFFFF02`), `FS_ERR_INVAL` (`0xFFFFFFFFFFFFFF03`), `FS_ERR_IO` (`0xFFFFFFFFFFFFFF04`) e `CAP_EACCES` (`0xFFFFFFFFFFFFFFF3`).
- **`netd.elf` (canais `3` req / `4` rep, SHM `1` 4 KiB + SHM dinâmica via `SYS_IPC_SEND_CAP`):**
  - `NET_OP_PING (1)`, `NET_OP_UDP_HOST (2)`, `NET_OP_SHUTDOWN (3)`, `NET_OP_UDP_GET (4)` (ACK + CRC32), `NET_OP_ATTACH_DL_SHM (5)`, `NET_OP_TCP_HTTP (6)`, `NET_OP_PING_RICH (7)`, `NET_OP_DNS (8)`, `NET_OP_HTTPGET (9)`, `NET_OP_DHCP (10)` (DHCPv4 DISCOVER/OFFER/REQUEST/ACK + fallback estático), `NET_OP_WGET (11)` (download HTTP/1.0 para SHM0 + persistência via `fsd`)
- **`rts-wm.elf` (canais `5` req / `6` rep, GOP até 16 MiB):**
  - `WM_OP_PRINT (1)`, `WM_OP_POLL_MOUSE (2)`, `WM_OP_SHUTDOWN (3)`, `WM_OP_PUTC (4)` (eco de até 6 bytes/msg no terminal `64×36` com scroll), `WM_OP_CLEAR (5)` (limpa terminal e reseta cursor)

---

## 6. Layout em Disco do `RTSFS v3` (`disk.img` / `rts-data-vbox.vhd`)

| Setores (512 B) | Função |
| :--- | :--- |
| `0` | Cabeçalho de identificação opcional (`"RTS-DISK-V1"` em `disk.img`) |
| `1` | Setor de self-test de persistência bruta do VirtIO-Blk |
| `12 .. 15` | Tabela de Entradas `RTSFS v3` (**64 entradas × 32 bytes** = 2 KiB): `meta` (`type[7:0]` 1=FILE/2=DIR, `name_len[15:8]`, `entry_id[23:16]`, `parent_id[31:24]` 0=raiz, `file_size[63:32]`), `loc` (`start_sec[31:0]`, `sec_cnt[63:32]`), `name_lo`, `name_hi` |
| `16` | Superbloco `RTSFS v3`: magic `"RTSFS003"`, `next_free_sec` (inicia em `18`), `version=3`, `max_entries=64`, `next_entry_id` |
| `17` | Legado `RTSFS v2` (lido apenas durante migração automática e segura `v2 -> v3` no boot AHCI) |
| `18 .. N` | Área de dados contíguos multi-setor (arquivos de até 58 KiB / `0xE800` bytes); gravações e metadados executam flush automático via `SYS_BLK_FLUSH` |
