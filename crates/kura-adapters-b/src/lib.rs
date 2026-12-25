//! Extended recruitment platform adapters for OpenKura:
//! - 前程无忧 (51job): `job51`, `job51_areas`, `job51_im`
//! - 58同城: `job58`, `job58_areas`, `job58_im`
//! - 鱼泡直聘 (Yupao): `yupao`, `yupao_areas`, `yupao_im`

pub mod html;
pub mod job51;
pub mod job51_areas;
pub mod job51_im;
pub mod job58;
pub mod job58_areas;
pub mod job58_im;
pub mod yupao;
pub mod yupao_areas;
pub mod yupao_im;

pub use job51::{Job51Adapter, Job51InboxItem};
pub use job51_im::Job51ImSecrets;
pub use job58::Job58Adapter;
pub use yupao::{YupaoAdapter, YupaoInboxItem};

/// Scroll `selector` into view and left-click its bounding-box center.
pub(crate) async fn click_selector(
    page: &dyn kura_types::PageHandle,
    selector: &str,
) -> Result<(), kura_types::KuraError> {
    let sel_json = serde_json::to_string(selector).expect("selector JSON");
    let rect = page
        .evaluate(&format!(
            "(() => {{ const el = document.querySelector({sel_json}); if (!el) return null; el.scrollIntoView({{block:'center'}}); const r = el.getBoundingClientRect(); return {{x: r.left + r.width/2, y: r.top + r.height/2}}; }})()"
        ))
        .await?;
    let (Some(x), Some(y)) = (
        rect.get("x").and_then(|v| v.as_f64()),
        rect.get("y").and_then(|v| v.as_f64()),
    ) else {
        return Err(kura_types::KuraError::ClickNotDispatched(format!(
            "找不到可点击元素：{selector}"
        )));
    };
    page.click(x, y, kura_types::MouseButton::Left).await
}

#[cfg(test)]
mod tests;
