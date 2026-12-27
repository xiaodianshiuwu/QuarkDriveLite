//! SHA-1 prefix state for both legacy OSS `X-Oss-Hash-Ctx` and `pds_version="std"`
//! `parallel_sha1_ctx` wire protocols (AGPL-3.0-only).
//!
//! On macOS, uses system `CommonCrypto` (`CC_SHA1_Update`, ARMv8 SHA-1 hardware instructions,
//! ~3.3 GiB/s) while keeping the exact same unpadded state export contract.
//! On Linux/Windows/Android, uses RustCrypto's `sha1::compress` kernel (`opt-level = 3`).
//! Only 64-byte block-aligned prefixes are exported; a final digest is never substituted.
use crate::manager::{err, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
#[cfg(not(target_os = "macos"))]
use sha1::digest::{block_buffer::EagerBuffer, consts::U64};

/// Unpadded SHA-1 state exported for `pds_version="std"` `getUploadUrls` `parallel_sha1_ctx`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct StdSha1Ctx {
    pub(crate) h: [u32; 5],
    pub(crate) part_offset: u64,
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    #[repr(C)]
    #[derive(Clone)]
    struct CcSha1Ctx {
        h0: u32,
        h1: u32,
        h2: u32,
        h3: u32,
        h4: u32,
        nl: u32,
        nh: u32,
        data: [u32; 16],
        num: u32,
    }

    extern "C" {
        fn CC_SHA1_Init(c: *mut CcSha1Ctx) -> i32;
        fn CC_SHA1_Update(c: *mut CcSha1Ctx, data: *const std::ffi::c_void, len: u32) -> i32;
        fn CC_SHA1_Final(md: *mut u8, c: *mut CcSha1Ctx) -> i32;
    }

    #[derive(Clone)]
    pub(super) struct Inner {
        ctx: CcSha1Ctx,
        pub(super) bytes: u64,
    }

    impl Inner {
        pub(super) fn new() -> Self {
            let mut ctx = CcSha1Ctx {
                h0: 0,
                h1: 0,
                h2: 0,
                h3: 0,
                h4: 0,
                nl: 0,
                nh: 0,
                data: [0; 16],
                num: 0,
            };
            // SAFETY: `ctx` is a valid, aligned `CC_SHA1_CTX` struct matching `<CommonCrypto/CommonDigest.h>`.
            unsafe {
                CC_SHA1_Init(&mut ctx);
            }
            Self { ctx, bytes: 0 }
        }

        pub(super) fn update(&mut self, mut input: &[u8]) -> Result<()> {
            self.bytes = self
                .bytes
                .checked_add(input.len() as u64)
                .filter(|n| *n <= u64::MAX / 8)
                .ok_or_else(|| err("INVALID_ARG", "上传文件超过 SHA-1 长度上限"))?;
            while !input.is_empty() {
                let take = input.len().min(u32::MAX as usize);
                // SAFETY: `input` is a valid readable slice of length `take` and `self.ctx` is initialized.
                unsafe {
                    CC_SHA1_Update(&mut self.ctx, input.as_ptr().cast(), take as u32);
                }
                input = &input[take..];
            }
            Ok(())
        }

        pub(super) fn finalize_hex(mut self) -> Result<String> {
            let mut digest = [0u8; 20];
            // SAFETY: `digest` has length 20 (CC_SHA1_DIGEST_LENGTH) and `self.ctx` is initialized.
            unsafe {
                CC_SHA1_Final(digest.as_mut_ptr(), &mut self.ctx);
            }
            Ok(hex::encode(digest))
        }

        pub(super) fn is_block_aligned(&self) -> bool {
            self.ctx.num == 0 && self.bytes.is_multiple_of(64)
        }

        pub(super) fn words(&self) -> [u32; 5] {
            [self.ctx.h0, self.ctx.h1, self.ctx.h2, self.ctx.h3, self.ctx.h4]
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;

    #[derive(Clone)]
    pub(super) struct Inner {
        words: [u32; 5],
        pub(super) bytes: u64,
        buffer: EagerBuffer<U64>,
    }

    impl Inner {
        pub(super) fn new() -> Self {
            Self {
                words: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0],
                bytes: 0,
                buffer: EagerBuffer::default(),
            }
        }

        pub(super) fn update(&mut self, input: &[u8]) -> Result<()> {
            self.bytes = self
                .bytes
                .checked_add(input.len() as u64)
                .filter(|n| *n <= u64::MAX / 8)
                .ok_or_else(|| err("INVALID_ARG", "上传文件超过 SHA-1 长度上限"))?;
            self.buffer
                .digest_blocks(input, |blocks| sha1::compress(&mut self.words, blocks));
            Ok(())
        }

        pub(super) fn finalize_hex(mut self) -> Result<String> {
            let bits = self
                .bytes
                .checked_mul(8)
                .ok_or_else(|| err("INVALID_ARG", "上传文件过大"))?;
            self.buffer.len64_padding_be(bits, |block| {
                sha1::compress(&mut self.words, std::slice::from_ref(block));
            });
            let mut out = String::with_capacity(40);
            for w in self.words {
                use std::fmt::Write;
                let _ = write!(&mut out, "{w:08x}");
            }
            Ok(out)
        }

        pub(super) fn is_block_aligned(&self) -> bool {
            self.buffer.get_pos() == 0
        }

        pub(super) fn words(&self) -> [u32; 5] {
            self.words
        }
    }
}

#[derive(Clone)]
pub(crate) struct Sha1State {
    inner: platform::Inner,
}

impl Sha1State {
    pub(crate) fn new() -> Self {
        Self {
            inner: platform::Inner::new(),
        }
    }

    pub(crate) fn update(&mut self, input: &[u8]) -> Result<()> {
        self.inner.update(input)
    }

    pub(crate) fn finalize_hex(self) -> Result<String> {
        self.inner.finalize_hex()
    }

    pub(crate) fn export_std_ctx(&self) -> Result<StdSha1Ctx> {
        if !self.inner.is_block_aligned() {
            return Err(err("CONTENT_MISMATCH", "上传哈希前缀未按 64 字节对齐"));
        }
        Ok(StdSha1Ctx {
            h: self.inner.words(),
            part_offset: self.inner.bytes,
        })
    }

    pub(crate) fn export_base64(&self) -> Result<String> {
        if !self.inner.is_block_aligned() {
            return Err(err("CONTENT_MISMATCH", "上传哈希前缀未按 64 字节对齐"));
        }
        #[derive(Serialize)]
        #[allow(non_snake_case)]
        struct Context {
            hash_type: &'static str,
            h0: String,
            h1: String,
            h2: String,
            h3: String,
            h4: String,
            Nl: String,
            Nh: String,
            data: &'static str,
            num: &'static str,
        }
        let bits = self
            .inner
            .bytes
            .checked_mul(8)
            .ok_or_else(|| err("INVALID_ARG", "上传文件过大"))?;
        let words = self.inner.words();
        let context = Context {
            hash_type: "sha1",
            h0: words[0].to_string(),
            h1: words[1].to_string(),
            h2: words[2].to_string(),
            h3: words[3].to_string(),
            h4: words[4].to_string(),
            Nl: (bits as u32).to_string(),
            Nh: ((bits >> 32) as u32).to_string(),
            data: "",
            num: "0",
        };
        Ok(STANDARD.encode(
            serde_json::to_vec(&context).map_err(|_| err("LOCAL_IO", "上传哈希状态编码失败"))?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};

    #[test]
    fn real_compression_matches_standard_digest_across_buffer_boundaries() {
        for size in [0, 1, 55, 56, 63, 64, 65, 127, 128, 4097, 65536 + 7, 4 * 1024 * 1024] {
            let bytes: Vec<_> = (0..size).map(|i| ((i * 71 + i / 17) % 256) as u8).collect();
            for chunk in [1, 13, 64, 1024, 65536] {
                if size >= 1024 * 1024 && chunk < 1024 {
                    continue;
                }
                let mut state = Sha1State::new();
                for data in bytes.chunks(chunk) {
                    state.update(data).unwrap();
                }
                assert_eq!(
                    state.finalize_hex().unwrap(),
                    format!("{:x}", Sha1::digest(&bytes)),
                    "size={size} chunk={chunk}"
                );
            }
        }
    }

    #[test]
    fn exports_real_unpadded_prefix_std_ctx_and_bit_counter_high_word() {
        let mut state = Sha1State::new();
        state.update(&[b'a'; 64]).unwrap();
        let std_ctx = state.export_std_ctx().unwrap();
        assert_eq!(std_ctx.h[0], 3662244075);
        assert_eq!(std_ctx.part_offset, 64);

        let context: serde_json::Value =
            serde_json::from_slice(&STANDARD.decode(state.export_base64().unwrap()).unwrap())
                .unwrap();
        assert_eq!(context["h0"], "3662244075"); // Independently recorded evaluation fixture, before padding.
        assert_eq!(context["Nl"], "512");
        assert_eq!(context["Nh"], "0");
        state.inner.bytes = 512 * 1024 * 1024 + 64;
        let context: serde_json::Value =
            serde_json::from_slice(&STANDARD.decode(state.export_base64().unwrap()).unwrap())
                .unwrap();
        assert_eq!(context["Nl"], "512");
        assert_eq!(context["Nh"], "1");
        state.update(&[1]).unwrap();
        assert!(state.export_base64().is_err());
        assert!(state.export_std_ctx().is_err());
    }
}
