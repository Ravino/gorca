// SPDX-License-Identifier: GPL-3.0-or-later
//! Everything that needs `unsafe` or a `#[target_feature]` attribute lives here (ADR-0027 CD-9).

pub mod mem;

#[cfg(target_arch = "aarch64")]
pub(crate) mod aarch64;
#[cfg(target_arch = "x86_64")]
pub(crate) mod x86;

#[cfg(target_arch = "aarch64")]
pub(crate) mod neon_f32;

#[cfg(target_arch = "x86_64")]
pub(crate) mod common_prefix_x86;
#[cfg(target_arch = "x86_64")]
pub(crate) mod f32_axpy_x86;
#[cfg(target_arch = "x86_64")]
pub(crate) mod f32_dot_x86;
#[cfg(target_arch = "x86_64")]
pub(crate) mod f32_elem_x86;
#[cfg(target_arch = "x86_64")]
pub(crate) mod f32_gemm_x86;
#[cfg(target_arch = "x86_64")]
pub(crate) mod f32_l2sq_x86;
#[cfg(target_arch = "x86_64")]
pub(crate) mod f32_matvec_x86;
#[cfg(target_arch = "x86_64")]
pub(crate) mod f32_softmax_x86;
#[cfg(target_arch = "x86_64")]
pub(crate) mod f32_topk_x86;
#[cfg(target_arch = "x86_64")]
pub(crate) mod utf8_extend_x86;
#[cfg(target_arch = "x86_64")]
pub(crate) mod utf8_scalar_count_x86;
