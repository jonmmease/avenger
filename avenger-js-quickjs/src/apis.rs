//! Native globals for synchronous JavaScript functions.
use llrt_utils::primordials::{BasePrimordials, Primordial};
use rquickjs::{Class, Ctx, Result};

pub(super) fn register(ctx: &Ctx<'_>) -> Result<()> {
    BasePrimordials::init(ctx)?;
    let globals = ctx.globals();
    Class::<llrt_util::text_encoder::TextEncoder>::define(&globals)?;
    Class::<llrt_util::text_decoder::TextDecoder>::define(&globals)?;
    // The pinned encoder cannot establish bounds for every destination view.
    ctx.eval::<(), _>("'use strict'; delete TextEncoder.prototype.encodeInto;")?;
    Ok(())
}
