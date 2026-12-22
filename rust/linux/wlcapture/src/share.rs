//! Which GPU makes the buffers, and in which layout, when another one may read them.
use super::Error;
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// How the compositor's pictures reach the GPU that reads them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Share {
    /// One GPU draws and reads them, in the layout it likes best.
    SameGpu,
    /// Two GPUs do: rows of pixels in order, the one layout every GPU reads.
    Linear,
}
/// Where to make the buffers (`None`: on the first GPU) and how they are shared.
///
/// `compositor` and `reader` are GPUs in any naming, as long as it is the same for both.
/// `several`: this PC has more than one GPU. The buffers belong on the compositor's GPU, which
/// may be unable to draw into another's memory; a compositor that does not name its GPU gets
/// them from the reader's.
pub fn plan<T: PartialEq>(
    compositor: Option<T>,
    reader: Option<T>,
    several: bool,
) -> (Option<T>, Share) {
    let share = match (&compositor, &reader) {
        (Some(compositor), Some(reader)) if compositor != reader => Share::Linear,
        (None, Some(_)) if several => Share::Linear,
        _ => Share::SameGpu,
    };
    (compositor.or(reader), share)
}
const LINEAR: u64 = 0;
/// Of the layouts the compositor draws, those to choose from. Empty: the driver chooses.
pub(crate) fn layouts(share: Share, offered: &[u64]) -> Option<Vec<u64>> {
    match share {
        Share::SameGpu => Some(offered.to_vec()),
        Share::Linear if offered.is_empty() || offered.contains(&LINEAR) => Some(vec![LINEAR]),
        Share::Linear => None,
    }
}

/// The GPU's place on the bus, the same for its card and its render node.
fn place(number: u64) -> Option<PathBuf> {
    let (major, minor) = (libc::major(number), libc::minor(number));
    std::fs::canonicalize(format!("/sys/dev/char/{major}:{minor}/device")).ok()
}
fn number(node: &Path) -> Option<u64> {
    std::fs::metadata(node).ok().map(|node| node.rdev())
}
/// The render nodes, in order.
pub(crate) fn render_nodes() -> Vec<PathBuf> {
    use std::os::unix::fs::FileTypeExt;
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("renderD"))
        .map(|entry| entry.path())
        .filter(|path| std::fs::metadata(path).is_ok_and(|node| node.file_type().is_char_device()))
        .collect();
    nodes.sort();
    nodes
}
/// The render node of the GPU with the device number `wanted`, which may be its card's.
pub(crate) fn render_node(wanted: u64) -> Option<PathBuf> {
    let gpu = place(wanted);
    render_nodes().into_iter().find(|node| {
        let number = number(node);
        number == Some(wanted) || (gpu.is_some() && number.and_then(place) == gpu)
    })
}
/// [`plan`] for the GPUs of this PC.
pub(crate) fn place_buffers(
    compositor: Option<u64>,
    reader: Option<&Path>,
) -> Result<(PathBuf, Share), Error> {
    let nodes = render_nodes();
    // By number, so that a link to a node is that node.
    let reader = reader.map(|reader| {
        number(reader)
            .and_then(render_node)
            .unwrap_or_else(|| reader.to_owned())
    });
    let (node, share) = plan(compositor.and_then(render_node), reader, nodes.len() > 1);
    let node = node
        .or_else(|| nodes.into_iter().next())
        .ok_or_else(|| Error::Buffer("no GPU".into()))?;
    Ok((node, share))
}
/// NVIDIA's compressed layouts (`DRM_FORMAT_MOD_NVIDIA_BLOCK_LINEAR_2D`, bits 23 to 25). KWin draws
/// them with EGL, but NVIDIA's Vulkan, which reads the pictures for NVENC, does not import them.
fn nvidia_compressed(layout: u64) -> bool {
    layout >> 56 == 3 && layout & 0x10 != 0 && layout >> 23 & 7 != 0
}
/// The layouts to ask a compositor on the GPU `compositor` for, when the GPU at `reader` reads
/// its pictures. `None`: they have none in common.
pub fn shared_layouts(
    compositor: Option<u64>,
    reader: Option<&Path>,
    offered: &[u64],
) -> Option<(Vec<u64>, Share)> {
    let (_, share) = place_buffers(compositor, reader).ok()?;
    layouts(share, offered)
        .map(|mut layouts| {
            layouts.retain(|layout| !nvidia_compressed(*layout));
            layouts
        })
        .filter(|layouts| !offered.is_empty() && !layouts.is_empty())
        .map(|layouts| (layouts, share))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_nvidias_compressed_layouts_are_left_out() {
        assert!(nvidia_compressed(0x0300_0000_00e0_8014));
        assert!(!nvidia_compressed(0x0300_0000_0060_6014));
        assert!(!nvidia_compressed(LINEAR));
        // AMD, with the same low bits.
        assert!(!nvidia_compressed(0x0200_0000_00e0_8014));
    }
    #[test]
    fn buffers_live_on_the_compositors_gpu_and_only_two_gpus_need_linear_ones() {
        // One GPU, or the reader is the compositor's.
        assert_eq!(
            plan(Some("dgpu"), Some("dgpu"), true),
            (Some("dgpu"), Share::SameGpu)
        );
        assert_eq!(
            plan(None, Some("dgpu"), false),
            (Some("dgpu"), Share::SameGpu)
        );
        // The game and the desktop on one, the encoder on the other.
        assert_eq!(
            plan(Some("dgpu"), Some("igpu"), true),
            (Some("dgpu"), Share::Linear)
        );
        assert_eq!(
            plan(Some("igpu"), Some("dgpu"), true),
            (Some("igpu"), Share::Linear)
        );
        // A compositor that does not say (wlr-screencopy).
        assert_eq!(
            plan(None, Some("igpu"), true),
            (Some("igpu"), Share::Linear)
        );
        // Nobody named a reader.
        assert_eq!(
            plan(Some("dgpu"), None, true),
            (Some("dgpu"), Share::SameGpu)
        );
        assert_eq!(plan::<&str>(None, None, true), (None, Share::SameGpu));
    }
    #[test]
    fn two_gpus_share_only_the_linear_layout() {
        let tiled = 0x0200_0000_0000_0001;
        assert_eq!(layouts(Share::SameGpu, &[tiled, 0]), Some(vec![tiled, 0]));
        assert_eq!(layouts(Share::SameGpu, &[]), Some(vec![]));
        assert_eq!(layouts(Share::Linear, &[tiled, 0]), Some(vec![0]));
        assert_eq!(layouts(Share::Linear, &[]), Some(vec![0]));
        assert_eq!(layouts(Share::Linear, &[tiled]), None);
    }
}
