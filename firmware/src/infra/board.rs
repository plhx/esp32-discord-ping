//! チップのリビジョンで変わる判断をまとめる。`cfg(chip_rev)` はこのモジュールだけで使う。
//!
//! v2 の挙動は v3 に合わせる (分岐は `v1` か、それ以外か)。`esp-hal` の下限だけは
//! v2 用の値になる。

use esp_hal::efuse;
use log::info;
use log::warn;

#[cfg(chip_rev = "v1")]
const CHIP_REV_MAJOR_TARGET: u8 = 1;
#[cfg(chip_rev = "v2")]
const CHIP_REV_MAJOR_TARGET: u8 = 2;
#[cfg(chip_rev = "v3")]
const CHIP_REV_MAJOR_TARGET: u8 = 3;

/// チップのリビジョンと、それによる動作の違いをログに出す。
///
/// 対象より古いチップは `esp_hal::init` が拒否するが、新しいチップでは動き続けるので、
/// 対象の指定違いはここで警告する。
pub fn report() {
    let chip_revision = efuse::chip_revision();
    info!("chip revision: {chip_revision:?}, build target: v{CHIP_REV_MAJOR_TARGET}.x");
    if chip_revision.major != CHIP_REV_MAJOR_TARGET {
        warn!("chip revision does not match the build target");
    }
    info!("cpu: {}", cpu_usage());
}

/// 使う CPU コア。起動処理は、どのリビジョンでも2つ目のコアを起動していない。
#[cfg(chip_rev = "v1")]
fn cpu_usage() -> &'static str {
    // v3.0 未満には `Instant::now` の不具合の報告がある (esp-hal#4903)。
    "single core"
}

#[cfg(not(chip_rev = "v1"))]
fn cpu_usage() -> &'static str {
    // TODO(v3): v3 の実機で確認してから、2つ目のコアを使うか決める。決まるまでは v1 と同じ。
    // 使う場合は、v2 を同じ扱いにできるかを改めて判断する (報告の対象は v3.0 未満)。
    "single core (TODO(v3): second core usage is undecided)"
}
