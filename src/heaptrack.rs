use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::profiler::AllocSite;
#[cfg(target_os = "linux")]
use crate::sha256::sha256_hex;

#[cfg(target_os = "linux")]
static HT_SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "linux")]
const HEAPTRACK_C_SRC: &str = r#"
#define _GNU_SOURCE
#include <dlfcn.h>
#include <execinfo.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define PTR_CAP (1u << 19)
#define PTR_MASK (PTR_CAP - 1u)
#define SITE_CAP 4096u
#define FRAME_DEPTH 8

typedef void *(*malloc_fn)(size_t);
typedef void *(*calloc_fn)(size_t, size_t);
typedef void *(*realloc_fn)(void *, size_t);
typedef void (*free_fn)(void *);
typedef int (*posix_memalign_fn)(void **, size_t, size_t);

static malloc_fn real_malloc = NULL;
static calloc_fn real_calloc = NULL;
static realloc_fn real_realloc = NULL;
static free_fn real_free = NULL;
static posix_memalign_fn real_posix_memalign = NULL;

static unsigned char boot_buf[65536];
static size_t boot_pos = 0;

static pthread_mutex_t ht_lock = PTHREAD_MUTEX_INITIALIZER;
static __thread int in_hook = 0;
static int ht_ready = 0;
static int ht_finishing = 0;

typedef struct {
    void *ptr;
    size_t size;
    uint32_t site_idx;
    uint8_t state;
} PtrSlot;

typedef struct {
    void *frames[FRAME_DEPTH];
    int nframes;
    uint64_t live_bytes;
    uint64_t peak_snap_bytes;
    uint64_t total_bytes;
    uint64_t alloc_count;
} SiteEntry;

static PtrSlot ptr_tab[PTR_CAP];
static size_t ptr_used = 0;

static SiteEntry sites[SITE_CAP];
static uint32_t site_count = 0;
static int site_hash[SITE_CAP * 2];

static uint64_t cur_live_bytes = 0;
static uint64_t peak_live_bytes = 0;
static uint64_t last_snap_peak = 0;
static uint64_t total_alloc_bytes = 0;
static uint64_t total_alloc_count = 0;

static int is_boot_ptr(const void *p) {
    uintptr_t u = (uintptr_t)p;
    uintptr_t b = (uintptr_t)boot_buf;
    return u >= b && u < b + sizeof(boot_buf);
}

static void resolve_real_fns(void) {
    if (real_malloc && real_calloc && real_realloc && real_free) return;
    in_hook = 1;
    if (!real_malloc) real_malloc = (malloc_fn)dlsym(RTLD_NEXT, "malloc");
    if (!real_calloc) real_calloc = (calloc_fn)dlsym(RTLD_NEXT, "calloc");
    if (!real_realloc) real_realloc = (realloc_fn)dlsym(RTLD_NEXT, "realloc");
    if (!real_free) real_free = (free_fn)dlsym(RTLD_NEXT, "free");
    if (!real_posix_memalign) real_posix_memalign = (posix_memalign_fn)dlsym(RTLD_NEXT, "posix_memalign");
    in_hook = 0;
}

__attribute__((constructor))
static void ht_init(void) {
    resolve_real_fns();
    in_hook = 1;
    void *warm[4];
    (void)backtrace(warm, 4);
    for (size_t i = 0; i < SITE_CAP * 2; ++i) site_hash[i] = -1;
    ht_ready = 1;
    in_hook = 0;
}

static uint64_t hash_ptr(uintptr_t x) {
    x ^= x >> 33;
    x *= 0xff51afd7ed558ccdULL;
    x ^= x >> 33;
    x *= 0xc4ceb9fe1a85ec53ULL;
    x ^= x >> 33;
    return x;
}

static uint32_t intern_site(void *const *frames, int nframes) {
    uint64_t h = 1469598103934665603ULL;
    for (int i = 0; i < nframes; ++i) {
        h ^= (uintptr_t)frames[i];
        h *= 1099511628211ULL;
    }
    uint32_t mask = (SITE_CAP * 2) - 1;
    uint32_t idx = (uint32_t)(h & mask);
    for (uint32_t probe = 0; probe < SITE_CAP * 2; ++probe) {
        int slot = site_hash[idx];
        if (slot < 0) {
            if (site_count >= SITE_CAP) return SITE_CAP - 1;
            uint32_t id = site_count++;
            sites[id].nframes = nframes;
            for (int i = 0; i < nframes; ++i) sites[id].frames[i] = frames[i];
            sites[id].live_bytes = 0;
            sites[id].peak_snap_bytes = 0;
            sites[id].total_bytes = 0;
            sites[id].alloc_count = 0;
            site_hash[idx] = (int)id;
            return id;
        }
        SiteEntry *e = &sites[slot];
        if (e->nframes == nframes && memcmp(e->frames, frames, (size_t)nframes * sizeof(void *)) == 0) {
            return (uint32_t)slot;
        }
        idx = (idx + 1u) & mask;
    }
    return 0;
}

static void ptr_insert(void *ptr, size_t size, uint32_t site_idx) {
    if (ptr_used >= (PTR_CAP * 3u) / 4u) return;
    uint32_t idx = (uint32_t)(hash_ptr((uintptr_t)ptr) & PTR_MASK);
    int first_tomb = -1;
    for (uint32_t p = 0; p < 128; ++p) {
        uint8_t st = ptr_tab[idx].state;
        if (st == 0) {
            uint32_t dst = (first_tomb >= 0) ? (uint32_t)first_tomb : idx;
            ptr_tab[dst].ptr = ptr;
            ptr_tab[dst].size = size;
            ptr_tab[dst].site_idx = site_idx;
            ptr_tab[dst].state = 1;
            ptr_used++;
            return;
        }
        if (st == 1 && ptr_tab[idx].ptr == ptr) {
            ptr_tab[idx].size = size;
            ptr_tab[idx].site_idx = site_idx;
            return;
        }
        if (st == 2 && first_tomb < 0) first_tomb = (int)idx;
        idx = (idx + 1u) & PTR_MASK;
    }
}

static int ptr_remove(void *ptr, size_t *out_size, uint32_t *out_site) {
    uint32_t idx = (uint32_t)(hash_ptr((uintptr_t)ptr) & PTR_MASK);
    for (uint32_t p = 0; p < 128; ++p) {
        uint8_t st = ptr_tab[idx].state;
        if (st == 0) return 0;
        if (st == 1 && ptr_tab[idx].ptr == ptr) {
            *out_size = ptr_tab[idx].size;
            *out_site = ptr_tab[idx].site_idx;
            ptr_tab[idx].state = 2;
            ptr_tab[idx].ptr = NULL;
            if (ptr_used > 0) ptr_used--;
            return 1;
        }
        idx = (idx + 1u) & PTR_MASK;
    }
    return 0;
}

static void record_alloc(void *ptr, size_t size, void *ret0) {
    if (!ptr || !ht_ready || ht_finishing) return;
    void *raw[FRAME_DEPTH + 3];
    void *frames[FRAME_DEPTH];
    int nframes = 0;
    if (size >= 4096 || total_alloc_count < 8192 || (total_alloc_count & 15u) == 0) {
        int got = backtrace(raw, FRAME_DEPTH + 3);
        for (int i = 2; i < got && nframes < FRAME_DEPTH; ++i) {
            if (raw[i]) frames[nframes++] = raw[i];
        }
    }
    if (nframes == 0) {
        frames[0] = ret0;
        nframes = 1;
    }

    pthread_mutex_lock(&ht_lock);
    uint32_t sid = intern_site(frames, nframes);
    SiteEntry *s = &sites[sid];
    s->live_bytes += (uint64_t)size;
    s->total_bytes += (uint64_t)size;
    s->alloc_count += 1;
    total_alloc_bytes += (uint64_t)size;
    total_alloc_count += 1;
    cur_live_bytes += (uint64_t)size;
    ptr_insert(ptr, size, sid);
    if (cur_live_bytes > peak_live_bytes) {
        peak_live_bytes = cur_live_bytes;
        if (site_count <= 256 || cur_live_bytes >= last_snap_peak + (last_snap_peak >> 5) + 4096) {
            last_snap_peak = cur_live_bytes;
            for (uint32_t i = 0; i < site_count; ++i) {
                sites[i].peak_snap_bytes = sites[i].live_bytes;
            }
        }
    }
    pthread_mutex_unlock(&ht_lock);
}

static void record_free(void *ptr) {
    if (!ptr || !ht_ready || ht_finishing || is_boot_ptr(ptr)) return;
    pthread_mutex_lock(&ht_lock);
    size_t old_size = 0;
    uint32_t sid = 0;
    if (ptr_remove(ptr, &old_size, &sid)) {
        if (cur_live_bytes >= old_size) cur_live_bytes -= old_size;
        else cur_live_bytes = 0;
        if (sid < site_count) {
            if (sites[sid].live_bytes >= old_size) sites[sid].live_bytes -= old_size;
            else sites[sid].live_bytes = 0;
        }
    }
    pthread_mutex_unlock(&ht_lock);
}

void *malloc(size_t size) {
    if (!real_malloc) resolve_real_fns();
    if (!real_malloc) {
        size_t aligned = (size + 15u) & ~15u;
        if (boot_pos + aligned > sizeof(boot_buf)) return NULL;
        void *p = boot_buf + boot_pos;
        boot_pos += aligned;
        return p;
    }
    if (in_hook) return real_malloc(size);
    in_hook = 1;
    void *ptr = real_malloc(size);
    record_alloc(ptr, size, __builtin_return_address(0));
    in_hook = 0;
    return ptr;
}

void *calloc(size_t nmemb, size_t size) {
    if (!real_calloc) resolve_real_fns();
    if (!real_calloc) {
        size_t tot = nmemb * size;
        size_t aligned = (tot + 15u) & ~15u;
        if (boot_pos + aligned > sizeof(boot_buf)) return NULL;
        void *p = boot_buf + boot_pos;
        boot_pos += aligned;
        memset(p, 0, tot);
        return p;
    }
    if (in_hook) return real_calloc(nmemb, size);
    in_hook = 1;
    void *ptr = real_calloc(nmemb, size);
    record_alloc(ptr, nmemb * size, __builtin_return_address(0));
    in_hook = 0;
    return ptr;
}

void *realloc(void *ptr, size_t size) {
    if (!real_realloc) resolve_real_fns();
    if (in_hook) return real_realloc(ptr, size);
    in_hook = 1;
    if (is_boot_ptr(ptr)) {
        void *np = real_malloc(size);
        if (np) record_alloc(np, size, __builtin_return_address(0));
        in_hook = 0;
        return np;
    }
    record_free(ptr);
    void *np = real_realloc(ptr, size);
    if (np && size > 0) record_alloc(np, size, __builtin_return_address(0));
    in_hook = 0;
    return np;
}

void free(void *ptr) {
    if (!ptr || is_boot_ptr(ptr)) return;
    if (!real_free) resolve_real_fns();
    if (!real_free) return;
    if (in_hook) {
        real_free(ptr);
        return;
    }
    in_hook = 1;
    record_free(ptr);
    real_free(ptr);
    in_hook = 0;
}

int posix_memalign(void **memptr, size_t alignment, size_t size) {
    if (!real_posix_memalign) resolve_real_fns();
    if (in_hook) return real_posix_memalign(memptr, alignment, size);
    in_hook = 1;
    int rc = real_posix_memalign(memptr, alignment, size);
    if (rc == 0 && memptr && *memptr) {
        record_alloc(*memptr, size, __builtin_return_address(0));
    }
    in_hook = 0;
    return rc;
}

static int is_allocator_dso(const char *path) {
    if (!path) return 1;
    return strstr(path, "oa_heaptrack") != NULL
        || strstr(path, "libstdc++") != NULL
        || strstr(path, "libc.so") != NULL
        || strstr(path, "libgcc_s") != NULL;
}

__attribute__((destructor))
static void ht_finish(void) {
    ht_finishing = 1;
    in_hook = 1;
    const char *prefix = getenv("OA_HEAPTRACK_PREFIX");
    if (!prefix || !prefix[0] || total_alloc_count == 0) return;

    char path[1024];
    snprintf(path, sizeof(path), "%s%ld.tsv", prefix, (long)getpid());
    FILE *f = fopen(path, "w");
    if (!f) return;

    char exe[512];
    ssize_t elen = readlink("/proc/self/exe", exe, sizeof(exe) - 1);
    if (elen > 0) exe[elen] = '\0';
    else strcpy(exe, "unknown");

    fprintf(f, "SUMMARY\t%s\t%llu\t%llu\t%llu\t%llu\n",
            exe,
            (unsigned long long)peak_live_bytes,
            (unsigned long long)total_alloc_bytes,
            (unsigned long long)total_alloc_count,
            (unsigned long long)cur_live_bytes);

    for (uint32_t i = 0; i < site_count; ++i) {
        SiteEntry *s = &sites[i];
        if (s->peak_snap_bytes == 0 && s->total_bytes < 4096) continue;
        fprintf(f, "SITE\t%llu\t%llu\t%llu",
                (unsigned long long)s->peak_snap_bytes,
                (unsigned long long)s->total_bytes,
                (unsigned long long)s->alloc_count);
        int emitted = 0;
        for (int k = 0; k < s->nframes; ++k) {
            Dl_info info;
            memset(&info, 0, sizeof(info));
            if (!dladdr(s->frames[k], &info) || !info.dli_fname) continue;
            if (is_allocator_dso(info.dli_fname) && emitted > 0) continue;
            const char *dso = info.dli_fname ? info.dli_fname : "";
            const char *sym = info.dli_sname ? info.dli_sname : "";
            uintptr_t abs_addr = (uintptr_t)s->frames[k];
            uintptr_t rel_addr = info.dli_fbase ? (abs_addr - (uintptr_t)info.dli_fbase) : abs_addr;
            fprintf(f, "\t%s\t0x%lx\t0x%lx\t%s", dso, (unsigned long)abs_addr, (unsigned long)rel_addr, sym);
            emitted++;
            if (!is_allocator_dso(info.dli_fname) && emitted >= 4) break;
        }
        if (emitted == 0) {
            fprintf(f, "\t\t0x%lx\t0x%lx\t", (unsigned long)(uintptr_t)s->frames[0], (unsigned long)(uintptr_t)s->frames[0]);
        }
        fprintf(f, "\n");
    }
    fclose(f);
}
"#;

/// One stack frame emitted per site by `liboa_heaptrack.so`.
#[derive(Debug, Clone)]
pub struct HeapTrackFrame {
    pub dso: String,
    pub abs_addr: String,
    pub rel_addr: String,
    pub sym: String,
}

/// Parsed raw output from the native `LD_PRELOAD` peak-heap interposer.
#[derive(Debug, Clone)]
pub struct HeapTrackRawSite {
    pub peak_live_bytes: u64,
    pub total_alloc_bytes: u64,
    pub alloc_count: u64,
    pub frames: Vec<HeapTrackFrame>,
}

#[derive(Debug, Clone)]
pub struct HeapTrackCapture {
    pub exe: String,
    pub peak_live_bytes: u64,
    pub total_alloc_bytes: u64,
    pub total_alloc_count: u64,
    pub leaked_live_bytes: u64,
    pub sites: Vec<HeapTrackRawSite>,
}

/// Result of a symbolized native peak-heap capture.
#[derive(Debug, Clone)]
pub struct HeapTrackSummary {
    pub exe: String,
    pub peak_live_kb: f64,
    pub total_alloc_kb: f64,
    pub total_alloc_count: u64,
    pub leaked_live_kb: f64,
    pub sites: Vec<AllocSite>,
}

/// Parses a `.tsv` capture emitted by `liboa_heaptrack.so`.
pub fn parse_heaptrack_tsv(raw: &str) -> Option<HeapTrackCapture> {
    let mut exe = String::new();
    let mut peak_live_bytes = 0u64;
    let mut total_alloc_bytes = 0u64;
    let mut total_alloc_count = 0u64;
    let mut leaked_live_bytes = 0u64;
    let mut saw_summary = false;
    let mut sites = Vec::new();

    for line in raw.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.is_empty() {
            continue;
        }
        match cols[0] {
            "SUMMARY" if cols.len() >= 6 => {
                exe = cols[1].to_string();
                peak_live_bytes = cols[2].parse().unwrap_or(0);
                total_alloc_bytes = cols[3].parse().unwrap_or(0);
                total_alloc_count = cols[4].parse().unwrap_or(0);
                leaked_live_bytes = cols[5].parse().unwrap_or(0);
                saw_summary = true;
            }
            "SITE" if cols.len() >= 8 => {
                let peak_b = cols[1].parse::<u64>().unwrap_or(0);
                let total_b = cols[2].parse::<u64>().unwrap_or(0);
                let count = cols[3].parse::<u64>().unwrap_or(0);
                if peak_b == 0 && total_b == 0 {
                    continue;
                }
                let mut frames = Vec::new();
                let mut pos = 4usize;
                while pos + 3 < cols.len() {
                    frames.push(HeapTrackFrame {
                        dso: cols[pos].to_string(),
                        abs_addr: cols[pos + 1].to_string(),
                        rel_addr: cols[pos + 2].to_string(),
                        sym: cols[pos + 3].to_string(),
                    });
                    pos += 4;
                }
                if frames.is_empty() {
                    continue;
                }
                sites.push(HeapTrackRawSite {
                    peak_live_bytes: peak_b,
                    total_alloc_bytes: total_b,
                    alloc_count: count,
                    frames,
                });
            }
            _ => {}
        }
    }

    if !saw_summary {
        return None;
    }

    Some(HeapTrackCapture {
        exe,
        peak_live_bytes,
        total_alloc_bytes,
        total_alloc_count,
        leaked_live_bytes,
        sites,
    })
}

fn is_shell_exe(exe: &str) -> bool {
    let name = Path::new(exe)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    matches!(name, "sh" | "dash" | "bash" | "zsh" | "ash" | "busybox")
}

/// Selects the highest-impact target process capture from a list of per-PID captures
/// (ignoring shell wrappers when any non-shell process capture is present).
pub fn select_best_capture(captures: Vec<HeapTrackCapture>) -> Option<HeapTrackCapture> {
    let has_non_shell = captures.iter().any(|c| !is_shell_exe(&c.exe));
    captures
        .into_iter()
        .filter(|c| !has_non_shell || !is_shell_exe(&c.exe))
        .max_by_key(|c| (c.peak_live_bytes, c.total_alloc_bytes))
}

fn elf_is_et_dyn(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return true;
    };
    use std::io::Read;
    let mut hdr = [0u8; 18];
    if f.read_exact(&mut hdr).is_err() || &hdr[0..4] != b"\x7fELF" {
        return true;
    }
    let e_type = u16::from_le_bytes([hdr[16], hdr[17]]);
    e_type == 3 // ET_DYN (PIE executable or shared library)
}

/// Parses `addr2line -e <dso> -f -C -p` output lines (`func at file:line`).
pub fn parse_addr2line_line(
    line: &str,
    cwd: &Path,
    canon_cwd: &Path,
) -> Option<(String, String, usize)> {
    let t = line.trim();
    if t.is_empty() {
        return None;
    }
    let (func_raw, loc_raw) = t.rsplit_once(" at ")?;
    let func = func_raw.trim();
    let loc = loc_raw
        .trim()
        .split(" (discriminator")
        .next()
        .unwrap_or("")
        .trim();
    let (file_part, line_part) = loc.rsplit_once(':')?;
    let line_no = line_part
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse::<usize>()
        .unwrap_or(0);
    if file_part.is_empty() || file_part == "??" || line_no == 0 {
        if !func.is_empty() && func != "??" {
            return Some((func.to_string(), String::new(), 0));
        }
        return None;
    }
    let p = Path::new(file_part);
    let display_file = if p.is_absolute() || file_part.starts_with('/') {
        let canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        if let Ok(rel) = canon.strip_prefix(canon_cwd) {
            rel.to_string_lossy().replace('\\', "/")
        } else {
            file_part.to_string()
        }
    } else {
        let _ = cwd;
        file_part.to_string()
    };
    let clean_func = if func == "??" {
        String::new()
    } else {
        func.to_string()
    };
    Some((clean_func, display_file, line_no))
}

fn hex_sub_one(hex: &str) -> String {
    let trimmed = hex.trim().trim_start_matches("0x").trim_start_matches("0X");
    if let Ok(v) = u64::from_str_radix(trimmed, 16) {
        if v > 0 {
            return format!("0x{:x}", v - 1);
        }
    }
    hex.to_string()
}

fn is_allocator_symbol(func: &str, file: &str) -> bool {
    let f = func.to_ascii_lowercase();
    let fl = file.to_ascii_lowercase();
    f.contains("globalalloc")
        || f.contains("__rust_alloc")
        || f.contains("__rust_realloc")
        || f.contains("alloc::alloc::")
        || f.contains("alloc::raw_vec::")
        || f.contains("std::sys::alloc::")
        || f.starts_with("operator new")
        || f.contains("std::__new_allocator")
        || f.contains("std::allocator")
        || f.contains("liboa_heaptrack")
        || f.ends_with("_mem_alloc")
        || f.ends_with("_mem_realloc")
        || f.ends_with("_mem_calloc")
        || matches!(
            f.as_str(),
            "xmalloc" | "xcalloc" | "xrealloc" | "emalloc" | "ecalloc" | "erealloc"
        )
        || fl.contains("/alloc/src/raw_vec")
        || fl.contains("/alloc/src/alloc.rs")
        || fl.contains("/sys/alloc/")
        || fl.contains("oa_heaptrack")
}

/// Symbolizes raw heaptrack sites via `addr2line` when available and aggregates top sites.
pub fn symbolize_capture(capture: HeapTrackCapture, cwd: &Path, top_k: usize) -> HeapTrackSummary {
    let canon_cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let has_addr2line = crate::runner::command_exists("addr2line");

    // Group all candidate stack frames by resolved DSO path so we invoke addr2line once per DSO.
    type FrameKey = (usize, usize);
    let mut by_dso: BTreeMap<PathBuf, Vec<(FrameKey, String)>> = BTreeMap::new();
    for (sidx, s) in capture.sites.iter().enumerate() {
        for (fidx, fr) in s.frames.iter().enumerate() {
            if fr.dso.is_empty() {
                continue;
            }
            let dso_path = if Path::new(&fr.dso).is_absolute() {
                PathBuf::from(&fr.dso)
            } else {
                cwd.join(&fr.dso)
            };
            if dso_path.is_file() {
                let raw_addr = if elf_is_et_dyn(&dso_path) {
                    &fr.rel_addr
                } else {
                    &fr.abs_addr
                };
                by_dso
                    .entry(dso_path)
                    .or_default()
                    .push(((sidx, fidx), hex_sub_one(raw_addr)));
            }
        }
    }

    let mut resolved: BTreeMap<(usize, usize), (String, String, usize)> = BTreeMap::new();
    if has_addr2line {
        for (dso, items) in &by_dso {
            let mut args = vec![
                "-e".to_string(),
                dso.to_string_lossy().to_string(),
                "-f".to_string(),
                "-C".to_string(),
                "-p".to_string(),
            ];
            for (_, addr) in items {
                args.push(addr.clone());
            }
            if let Ok(out) = Command::new("addr2line").args(&args).output() {
                if out.status.success() {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    for ((key, _), line) in items.iter().zip(stdout.lines()) {
                        if let Some(parsed) = parse_addr2line_line(line, cwd, &canon_cwd) {
                            resolved.insert(*key, parsed);
                        }
                    }
                }
            }
        }
    }

    let mut agg: BTreeMap<(String, usize, String), (u64, u64, u64)> = BTreeMap::new();
    for (sidx, s) in capture.sites.iter().enumerate() {
        // Pick the first non-allocator caller frame in the stack, preferring in-project files.
        let mut chosen: Option<(String, String, usize)> = None;
        let mut fallback: Option<(String, String, usize)> = None;
        for (fidx, fr) in s.frames.iter().enumerate() {
            let (func, file, line) = if let Some((rf, rfile, rline)) = resolved.get(&(sidx, fidx)) {
                let f = if rfile.is_empty() {
                    Path::new(&fr.dso)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&fr.dso)
                        .to_string()
                } else {
                    rfile.clone()
                };
                let fn_name = if rf.is_empty() {
                    fr.sym.clone()
                } else {
                    rf.clone()
                };
                (fn_name, f, *rline)
            } else {
                let f = Path::new(&fr.dso)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&fr.dso)
                    .to_string();
                (fr.sym.clone(), f, 0usize)
            };
            if fallback.is_none() {
                fallback = Some((func.clone(), file.clone(), line));
            }
            if !is_allocator_symbol(&func, &file) {
                let in_proj = line > 0 && !Path::new(&file).is_absolute();
                if in_proj || chosen.is_none() {
                    chosen = Some((func, file, line));
                    if in_proj {
                        break;
                    }
                }
            }
        }
        let (func, file, line) = chosen
            .or(fallback)
            .unwrap_or_else(|| (String::new(), "unknown".to_string(), 0));
        let entry = agg.entry((file, line, func)).or_insert((0, 0, 0));
        entry.0 += s.peak_live_bytes;
        entry.1 += s.total_alloc_bytes;
        entry.2 += s.alloc_count;
    }

    let mut rows: Vec<(String, usize, String, u64, u64, u64)> = agg
        .into_iter()
        .map(|((file, line, func), (peak_b, tot_b, cnt))| (file, line, func, peak_b, tot_b, cnt))
        .collect();
    // Sort primarily by live bytes at peak high-water mark, breaking ties by total alloc churn.
    rows.sort_by(|a, b| {
        b.3.cmp(&a.3)
            .then_with(|| b.4.cmp(&a.4))
            .then_with(|| b.5.cmp(&a.5))
    });

    let sites: Vec<AllocSite> = rows
        .into_iter()
        .take(top_k)
        .map(|(file, line, func, peak_b, tot_b, cnt)| {
            let display_bytes = if peak_b > 0 { peak_b } else { tot_b };
            let size_kb = ((display_bytes as f64 / 1024.0) * 100.0).round() / 100.0;
            let fn_label = if func.is_empty() {
                if peak_b == 0 {
                    Some(format!("churn {:.1} KiB", tot_b as f64 / 1024.0))
                } else {
                    None
                }
            } else if peak_b > 0 && tot_b > peak_b * 2 {
                Some(format!(
                    "{func} (peak live, {:.1} KiB churn)",
                    tot_b as f64 / 1024.0
                ))
            } else if peak_b == 0 {
                Some(format!("{func} (churn only)"))
            } else {
                Some(func)
            };
            AllocSite {
                file,
                line,
                size_kb,
                count: cnt,
                function: fn_label,
            }
        })
        .collect();

    HeapTrackSummary {
        exe: capture.exe,
        peak_live_kb: ((capture.peak_live_bytes as f64 / 1024.0) * 100.0).round() / 100.0,
        total_alloc_kb: ((capture.total_alloc_bytes as f64 / 1024.0) * 100.0).round() / 100.0,
        total_alloc_count: capture.total_alloc_count,
        leaked_live_kb: ((capture.leaked_live_bytes as f64 / 1024.0) * 100.0).round() / 100.0,
        sites,
    }
}

/// Detects an installed C compiler (`cc`, `gcc`, or `clang`) for building the peak-heap interposer.
pub fn detect_c_compiler() -> Option<&'static str> {
    ["cc", "gcc", "clang"]
        .into_iter()
        .find(|c| crate::runner::command_exists(c))
}

#[cfg(target_os = "linux")]
fn ensure_heaptrack_so() -> Result<PathBuf, String> {
    let cc = detect_c_compiler()
        .ok_or_else(|| "no C compiler (cc/gcc/clang) found for --heap-track".to_string())?;
    let full_hash = sha256_hex(HEAPTRACK_C_SRC.as_bytes());
    let hash = crate::guard::hash_prefix(&full_hash, 12);
    let so_path = std::env::temp_dir().join(format!("liboa_heaptrack_{hash}.so"));
    if so_path.is_file() {
        return Ok(so_path);
    }
    let src_path = std::env::temp_dir().join(format!(
        "oa_heaptrack_{}_{}.c",
        std::process::id(),
        HT_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp_so = std::env::temp_dir().join(format!(
        "liboa_heaptrack_{}_{}.so.tmp",
        std::process::id(),
        HT_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&src_path, HEAPTRACK_C_SRC)
        .map_err(|e| format!("failed to write heaptrack interposer source: {e}"))?;
    let out = Command::new(cc)
        .args([
            "-O2",
            "-shared",
            "-fPIC",
            "-std=gnu11",
            "-o",
            &tmp_so.to_string_lossy(),
            &src_path.to_string_lossy(),
            "-ldl",
            "-lpthread",
        ])
        .output()
        .map_err(|e| format!("failed to invoke {cc} for --heap-track: {e}"))?;
    let _ = fs::remove_file(&src_path);
    if !out.status.success() {
        let _ = fs::remove_file(&tmp_so);
        return Err(format!(
            "failed to compile native heaptrack interposer with {cc}: {}",
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(400)
                .collect::<String>()
        ));
    }
    let _ = fs::rename(&tmp_so, &so_path);
    if so_path.is_file() {
        Ok(so_path)
    } else {
        Ok(tmp_so)
    }
}

/// Per-allocation-site change between two native `--heap-track` captures.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeapSiteDelta {
    pub site: String,
    pub before_kb: f64,
    pub after_kb: f64,
    pub delta_kb: f64,
    pub delta_pct: f64,
}

/// Differential summary comparing peak-live heap and churn between two runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeapDiff {
    pub before_peak_live_kb: f64,
    pub after_peak_live_kb: f64,
    pub peak_live_delta_pct: f64,
    pub before_total_alloc_kb: f64,
    pub after_total_alloc_kb: f64,
    pub total_alloc_delta_pct: f64,
    pub sites: Vec<HeapSiteDelta>,
}

fn normalize_alloc_site_key(site: &AllocSite) -> String {
    let base_fn = site
        .function
        .as_deref()
        .map(|f| {
            f.split(" (peak live,")
                .next()
                .unwrap_or(f)
                .split(" (churn only)")
                .next()
                .unwrap_or(f)
                .trim()
        })
        .unwrap_or("");
    let loc = if site.line > 0 {
        format!("{}:{}", site.file, site.line)
    } else {
        site.file.clone()
    };
    if base_fn.is_empty() {
        loc
    } else if loc.is_empty() || loc == "unknown" {
        base_fn.to_string()
    } else {
        format!("{base_fn} ({loc})")
    }
}

/// Computes a per-site peak-live heap diff between two `HeapTrackSummary` snapshots.
pub fn diff_heap_summaries(
    before: &HeapTrackSummary,
    after: &HeapTrackSummary,
    max_sites: usize,
) -> HeapDiff {
    let mut before_map: BTreeMap<String, f64> = BTreeMap::new();
    for s in &before.sites {
        *before_map.entry(normalize_alloc_site_key(s)).or_insert(0.0) += s.size_kb;
    }
    let mut after_map: BTreeMap<String, f64> = BTreeMap::new();
    for s in &after.sites {
        *after_map.entry(normalize_alloc_site_key(s)).or_insert(0.0) += s.size_kb;
    }

    let mut keys: Vec<String> = before_map.keys().chain(after_map.keys()).cloned().collect();
    keys.sort();
    keys.dedup();

    let mut sites: Vec<HeapSiteDelta> = keys
        .into_iter()
        .filter_map(|site| {
            let b = *before_map.get(&site).unwrap_or(&0.0);
            let a = *after_map.get(&site).unwrap_or(&0.0);
            let delta = ((a - b) * 100.0).round() / 100.0;
            if delta.abs() < 0.05 {
                return None;
            }
            let delta_pct = if b > 0.0 {
                (((a - b) / b) * 1000.0).round() / 10.0
            } else {
                100.0
            };
            Some(HeapSiteDelta {
                site,
                before_kb: (b * 100.0).round() / 100.0,
                after_kb: (a * 100.0).round() / 100.0,
                delta_kb: delta,
                delta_pct,
            })
        })
        .collect();

    sites.sort_by(|x, y| {
        y.delta_kb
            .abs()
            .total_cmp(&x.delta_kb.abs())
            .then_with(|| x.site.cmp(&y.site))
    });
    sites.truncate(max_sites.max(1));

    let peak_live_delta_pct = if before.peak_live_kb > 0.0 {
        (((after.peak_live_kb - before.peak_live_kb) / before.peak_live_kb) * 1000.0).round() / 10.0
    } else {
        0.0
    };
    let total_alloc_delta_pct = if before.total_alloc_kb > 0.0 {
        (((after.total_alloc_kb - before.total_alloc_kb) / before.total_alloc_kb) * 1000.0).round()
            / 10.0
    } else {
        0.0
    };

    HeapDiff {
        before_peak_live_kb: before.peak_live_kb,
        after_peak_live_kb: after.peak_live_kb,
        peak_live_delta_pct,
        before_total_alloc_kb: before.total_alloc_kb,
        after_total_alloc_kb: after.total_alloc_kb,
        total_alloc_delta_pct,
        sites,
    }
}

/// Runs `cmd` under Linux `LD_PRELOAD=liboa_heaptrack.so` and returns symbolized peak-live heap sites.
pub fn run_native_heaptrack(
    cmd: &str,
    cwd: &Path,
    top_k: usize,
) -> Result<HeapTrackSummary, String> {
    run_native_heaptrack_with_env(cmd, cwd, top_k, &[])
}

/// Runs `cmd` under Linux `LD_PRELOAD=liboa_heaptrack.so` with optional extra environment variables.
#[cfg(target_os = "linux")]
pub fn run_native_heaptrack_with_env(
    cmd: &str,
    cwd: &Path,
    top_k: usize,
    env_vars: &[(String, String)],
) -> Result<HeapTrackSummary, String> {
    let so_path = ensure_heaptrack_so()?;
    let seq = HT_SEQ.fetch_add(1, Ordering::Relaxed);
    let out_dir = std::env::temp_dir().join(format!("oa_ht_{}_{}", std::process::id(), seq));
    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("failed to create heaptrack output directory: {e}"))?;
    let prefix = out_dir.join("p_");

    let existing_preload = std::env::var("LD_PRELOAD").unwrap_or_default();
    let preload = if existing_preload.trim().is_empty() {
        so_path.to_string_lossy().to_string()
    } else {
        format!("{}:{existing_preload}", so_path.to_string_lossy())
    };

    let mut command = Command::new("sh");
    command
        .args(["-c", cmd])
        .current_dir(cwd)
        .env("LD_PRELOAD", preload)
        .env("OA_HEAPTRACK_PREFIX", prefix.to_string_lossy().as_ref());
    for (k, v) in env_vars {
        command.env(k, v);
    }
    let run = command
        .output()
        .map_err(|e| format!("failed to execute command under --heap-track: {e}"))?;

    let mut captures = Vec::new();
    if let Ok(entries) = fs::read_dir(&out_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("tsv") {
                if let Ok(raw) = fs::read_to_string(&p) {
                    if let Some(cap) = parse_heaptrack_tsv(&raw) {
                        captures.push(cap);
                    }
                }
            }
        }
    }
    let _ = fs::remove_dir_all(&out_dir);

    if !run.status.success() && captures.is_empty() {
        return Err(format!(
            "--heap-track command exited {}: {}",
            run.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&run.stderr)
                .chars()
                .take(300)
                .collect::<String>()
        ));
    }

    let best = select_best_capture(captures)
        .ok_or_else(|| "no native heap allocations were captured (target may be statically linked or non-native)".to_string())?;
    Ok(symbolize_capture(best, cwd, top_k))
}

#[cfg(not(target_os = "linux"))]
pub fn run_native_heaptrack_with_env(
    _cmd: &str,
    _cwd: &Path,
    _top_k: usize,
    _env_vars: &[(String, String)],
) -> Result<HeapTrackSummary, String> {
    Err("--heap-track native LD_PRELOAD interposer is currently supported on Linux".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_selects_non_shell_heaptrack_capture() {
        let shell_tsv = "SUMMARY\t/usr/bin/dash\t16384\t32768\t12\t0\n";
        let app_tsv = "\
SUMMARY\t/tmp/relinker\t104857600\t209715200\t4200\t4096\n\
SITE\t67108864\t67108864\t1\t/tmp/relinker\t0x401234\t0x1234\tScanCodeSection\n\
SITE\t17825792\t35651584\t2\t/tmp/relinker\t0x402000\t0x2000\t_convertSegment\n";
        let c1 = parse_heaptrack_tsv(shell_tsv).expect("shell capture");
        let c2 = parse_heaptrack_tsv(app_tsv).expect("app capture");
        let best = select_best_capture(vec![c1, c2]).expect("best capture");
        assert_eq!(best.exe, "/tmp/relinker");
        assert_eq!(best.peak_live_bytes, 104_857_600);
        let sym = symbolize_capture(best, Path::new("/tmp"), 5);
        assert_eq!(sym.sites.len(), 2);
        assert!((sym.sites[0].size_kb - 65536.0).abs() < 0.1);
        assert_eq!(sym.sites[0].function.as_deref(), Some("ScanCodeSection"));
    }

    #[test]
    fn parses_addr2line_output_with_discriminator() {
        let cwd = Path::new("/work/repo");
        let parsed = parse_addr2line_line(
            "Codegen::ScanCodeSection() at /work/repo/src/scanner.cpp:84 (discriminator 2)",
            cwd,
            cwd,
        )
        .expect("parsed");
        assert_eq!(parsed.0, "Codegen::ScanCodeSection()");
        assert_eq!(parsed.1, "src/scanner.cpp");
        assert_eq!(parsed.2, 84);
    }

    #[test]
    fn diffs_peak_live_heap_sites_and_strips_churn_suffix() {
        let before = HeapTrackSummary {
            exe: "/tmp/app_a".to_string(),
            peak_live_kb: 2048.0,
            total_alloc_kb: 10000.0,
            total_alloc_count: 5000,
            leaked_live_kb: 0.0,
            sites: vec![
                AllocSite {
                    file: "src/walk.rs".to_string(),
                    line: 42,
                    size_kb: 1500.0,
                    count: 1000,
                    function: Some("walk_dir (peak live, 8000.0 KiB churn)".to_string()),
                },
                AllocSite {
                    file: "src/tree.rs".to_string(),
                    line: 10,
                    size_kb: 500.0,
                    count: 500,
                    function: Some("build_node".to_string()),
                },
            ],
        };
        let after = HeapTrackSummary {
            exe: "/tmp/app_b".to_string(),
            peak_live_kb: 600.0,
            total_alloc_kb: 2500.0,
            total_alloc_count: 800,
            leaked_live_kb: 0.0,
            sites: vec![
                AllocSite {
                    file: "src/walk.rs".to_string(),
                    line: 42,
                    size_kb: 200.0,
                    count: 200,
                    function: Some("walk_dir".to_string()),
                },
                AllocSite {
                    file: "src/cache.rs".to_string(),
                    line: 15,
                    size_kb: 120.0,
                    count: 10,
                    function: Some("init_cache".to_string()),
                },
            ],
        };
        let diff = diff_heap_summaries(&before, &after, 8);
        assert!((diff.peak_live_delta_pct - (-70.7)).abs() < 0.2);
        assert!((diff.total_alloc_delta_pct - (-75.0)).abs() < 0.2);
        assert_eq!(diff.sites.len(), 3);
        assert_eq!(diff.sites[0].site, "walk_dir (src/walk.rs:42)");
        assert!((diff.sites[0].delta_kb - (-1300.0)).abs() < 0.01);
        assert_eq!(diff.sites[1].site, "build_node (src/tree.rs:10)");
        assert!((diff.sites[1].delta_kb - (-500.0)).abs() < 0.01);
        assert_eq!(diff.sites[2].site, "init_cache (src/cache.rs:15)");
        assert!((diff.sites[2].delta_kb - 120.0).abs() < 0.01);
    }
}
