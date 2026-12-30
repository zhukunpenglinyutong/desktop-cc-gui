//! Display coordinates, saved-state validation and placement policy.
use serde::{Deserialize, Serialize};

/// 默认窗口尺寸（逻辑像素），与建窗时的初始值一致。
const DEFAULT_WIDTH: f64 = 1400.0;
const DEFAULT_HEIGHT: f64 = 900.0;
/// 与建窗时的 `min_inner_size` 保持一致。
const MIN_WIDTH: f64 = 900.0;
const MIN_HEIGHT: f64 = 600.0;
/// 窗口矩形与显示器工作区的最小交集：宽高各至少这么多物理像素，且面积占比
/// 不低于 20%。低于阈值视为该显示器已不可用（拔掉副屏、改分辨率/缩放）。
const MIN_INTERSECT_PX: i64 = 120;
const MIN_INTERSECT_RATIO: f64 = 0.2;
/// 明显不合理的历史记录（显示器尺寸上限之外）按损坏处理。
const MAX_DIMENSION: u32 = 20_000;

/// 记录、校验与摆放使用的坐标单位：macOS 用逻辑点，其余平台用物理像素。
///
/// Windows（按显示器 DPI 感知）与 Linux 的物理像素是一张统一的虚拟屏幕坐标，
/// 窗口与各显示器可以直接比较。macOS 不是：tao 按「窗口当前所在屏」的倍数把点
/// 换算成物理像素，各显示器也各按自己的倍数换算。Retina 内建屏（2x）+ 普通外接
/// 屏（1x）时，同一个物理坐标在两边指的是不同位置——按物理像素恢复，外接屏上的
/// 窗口会被除以内建屏的倍数，落到内建屏上、尺寸减半。macOS 的全局坐标本来就以
/// 点为单位，因此那里一律记逻辑点。
pub(super) const LOGICAL_UNITS: bool = cfg!(target_os = "macos");

/// 坐标矩形（单位见 [`LOGICAL_UNITS`]），纯数据，便于单测不依赖真实窗口。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    fn right(&self) -> i64 {
        i64::from(self.x) + i64::from(self.width)
    }
    fn bottom(&self) -> i64 {
        i64::from(self.y) + i64::from(self.height)
    }
    fn area(&self) -> f64 {
        f64::from(self.width) * f64::from(self.height)
    }
    /// `(宽度交集, 高度交集)`，都不小于 0。
    pub(super) fn intersection(&self, other: &Rect) -> (i64, i64) {
        let w = self.right().min(other.right()) - i64::from(self.x).max(i64::from(other.x));
        let h = self.bottom().min(other.bottom()) - i64::from(self.y).max(i64::from(other.y));
        (w.max(0), h.max(0))
    }
}

/// 一块显示器的工作区，以及「逻辑像素 → 坐标单位」的倍数：物理像素坐标下是
/// 该显示器自己的缩放系数，逻辑点坐标下恒为 1。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Display {
    pub area: Rect,
    pub scale: f64,
}

/// 缩放系数兜底：拿不到或数值异常时按 1 处理，避免除零与 NaN。
fn valid_scale(scale_factor: f64) -> f64 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    }
}

/// tauri 报告的物理像素矩形 → 记录用的坐标单位。
///
/// `logical` 为真时按 `scale_factor` 除回逻辑点：tauri 在 macOS 上就是用同一个
/// 倍数（窗口取自身所在屏，显示器取自己的）把点乘成物理像素的。
pub(super) fn to_record_units(rect: Rect, scale_factor: f64, logical: bool) -> Rect {
    if !logical {
        return rect;
    }
    let scale = valid_scale(scale_factor);
    let points = |value: f64| (value / scale).round();
    Rect {
        x: points(f64::from(rect.x)) as i32,
        y: points(f64::from(rect.y)) as i32,
        width: points(f64::from(rect.width)) as u32,
        height: points(f64::from(rect.height)) as u32,
    }
}

/// 由 tauri 的显示器工作区（物理像素）与该屏缩放系数得到 [`Display`]。
pub(super) fn display_from(work_area: Rect, scale_factor: f64, logical: bool) -> Display {
    Display {
        area: to_record_units(work_area, scale_factor, logical),
        scale: if logical {
            1.0
        } else {
            valid_scale(scale_factor)
        },
    }
}

/// 落盘内容。宽高是 `inner_size()`，位置是 `outer_position()`，单位见
/// [`LOGICAL_UNITS`]（macOS 为逻辑点，其余平台为物理像素）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SavedState {
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    /// 仅用于诊断（跨 DPI 显示器时物理像素与逻辑尺寸的换算依据）。
    #[serde(default)]
    pub scale_factor: f64,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default)]
    pub fullscreen: bool,
}

impl SavedState {
    fn geometry(&self) -> Rect {
        Rect {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }

    /// 结构上像一条可用记录：尺寸在合理区间内、位置未明显溢出。
    pub(super) fn is_plausible(&self) -> bool {
        self.width >= 1
            && self.height >= 1
            && self.width <= MAX_DIMENSION
            && self.height <= MAX_DIMENSION
            && self.x.abs() < MAX_DIMENSION as i32
            && self.y.abs() < MAX_DIMENSION as i32
    }
}

/// 启动时决定怎么摆放窗口。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Placement {
    /// 有可用记录：应用保存的几何。
    Restore(Rect),
    /// 没有记录 / 记录损坏 / 记录落在已不存在的显示器上：默认尺寸，居中放在
    /// 主显示器（displays[0]）的工作区里。位置和尺寸都显式算好，不用系统的
    /// 「窗口摆在哪」——多显示器混合 DPI 下系统摆放不稳定。
    Default(Rect),
}

/// 恢复结论：几何 + 两个状态标志。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Resolution {
    pub placement: Placement,
    pub maximized: bool,
    pub fullscreen: bool,
}

/// 默认摆放：尺寸按主显示器工作区收缩逻辑像素的 1400×900，并居中。
fn default_placement(displays: &[Display]) -> Rect {
    let scale = displays
        .first()
        .map_or(1.0, |primary| primary.scale)
        .max(1.0);
    let width = (DEFAULT_WIDTH * scale).round() as u32;
    let height = (DEFAULT_HEIGHT * scale).round() as u32;
    let Some(primary) = displays.first().map(|display| display.area) else {
        return Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
    };
    let width = width.min(primary.width);
    let height = height.min(primary.height);
    Rect {
        x: primary.x + (i64::from(primary.width) - i64::from(width)).max(0) as i32 / 2,
        y: primary.y + (i64::from(primary.height) - i64::from(height)).max(0) as i32 / 2,
        width,
        height,
    }
}

impl Resolution {
    fn fallback(displays: &[Display]) -> Self {
        Self {
            placement: Placement::Default(default_placement(displays)),
            maximized: false,
            fullscreen: false,
        }
    }
}

/// 保存的矩形与某个显示器工作区是否有足够交集。交集过小说明该屏幕已不可用，
/// 恢复过去会得到看不见、也拖不回来的窗口。
fn visible_enough(rect: &Rect, displays: &[Display]) -> bool {
    displays.iter().any(|display| {
        let (w, h) = rect.intersection(&display.area);
        if w < MIN_INTERSECT_PX || h < MIN_INTERSECT_PX {
            return false;
        }
        let area = f64::from(w as u32) * f64::from(h as u32);
        area >= rect.area() * MIN_INTERSECT_RATIO
    })
}

/// 把恢复的尺寸钳制到目标显示器工作区与最小尺寸之间。
///
/// 目标显示器取与矩形交集最大的那一块（`visible_enough` 已保证至少有一块交集
/// 足够）。逻辑的最小尺寸按**目标显示器自己**的倍数换算：窗口恢复后就在那块屏
/// 上，系统也按它的 DPI 约束最小尺寸。按主显示器的倍数换算会在混合 DPI 下把
/// 副屏上合法的小窗口撑大（主屏 150%、副屏 100% 时，副屏上 1000×700 会被抬成
/// 1350×900）。工作区永远优先于最小尺寸：高 DPI 屏上 900×600 逻辑可能换算成
/// 比屏幕还大的物理尺寸，此时让步给屏幕，否则会恢复出一个比显示器还大的窗口。
fn clamp_size(rect: Rect, displays: &[Display]) -> Rect {
    let target = displays
        .iter()
        .max_by_key(|display| {
            let (w, h) = rect.intersection(&display.area);
            w.saturating_mul(h)
        })
        .copied();
    let scale = target.map_or(1.0, |display| display.scale).max(1.0);
    let min_w = (MIN_WIDTH * scale).round() as u32;
    let min_h = (MIN_HEIGHT * scale).round() as u32;
    let (max_w, max_h) = target
        .map(|display| (display.area.width, display.area.height))
        .unwrap_or((MAX_DIMENSION, MAX_DIMENSION));
    let clamp_axis = |value: u32, min: u32, max: u32| value.max(min.min(max)).min(max);
    Rect {
        width: clamp_axis(rect.width, min_w, max_w),
        height: clamp_axis(rect.height, min_h, max_h),
        ..rect
    }
}

/// 解析 + 校验 + 钳制，得到可应用的结论。纯函数，单测直接喂合成显示器。
/// `displays[0]` 是主显示器（默认摆放以它为中心）。
pub(crate) fn resolve(saved: Option<&SavedState>, displays: &[Display]) -> Resolution {
    let Some(saved) = saved.filter(|state| state.is_plausible()) else {
        return Resolution::fallback(displays);
    };
    if displays.is_empty() || !visible_enough(&saved.geometry(), displays) {
        // 显示器信息拿不到时也不冒险恢复：宁可默认居中，也不把窗口放到未知位置。
        return Resolution::fallback(displays);
    }
    Resolution {
        placement: Placement::Restore(clamp_size(saved.geometry(), displays)),
        maximized: saved.maximized,
        fullscreen: saved.fullscreen,
    }
}

/// 事件驱动的快照更新规则。
///
/// 最大化/全屏期间 `inner_size()` 是屏幕尺寸，不能覆盖普通几何；标志本身任何
/// 时刻都记录。返回新快照（`None` 表示这次事件不值得关注）。
pub(crate) fn state_after_event(
    previous: &SavedState,
    size: (u32, u32),
    position: (i32, i32),
    maximized: bool,
    fullscreen: bool,
    scale_factor: f64,
) -> SavedState {
    let mut next = previous.clone();
    if !maximized && !fullscreen && size.0 > 0 && size.1 > 0 {
        next.width = size.0;
        next.height = size.1;
        next.x = position.0;
        next.y = position.1;
        next.scale_factor = scale_factor;
    }
    next.maximized = maximized;
    next.fullscreen = fullscreen;
    next
}
