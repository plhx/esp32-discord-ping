//! 対象のチップのリビジョンを、ビルドの設定から決める。
//!
//! 設定は `ESP_HAL_CONFIG_MIN_CHIP_REVISION` だけにし、そこから `cfg(chip_rev = "..")` を作る。
//! `esp-hal` の下限とコードの分岐が食い違わないようにするため。

const MIN_CHIP_REVISION_ENV: &str = "ESP_HAL_CONFIG_MIN_CHIP_REVISION";

pub fn generate() {
    println!("cargo:rerun-if-env-changed={MIN_CHIP_REVISION_ENV}");
    println!(r#"cargo:rustc-check-cfg=cfg(chip_rev, values("v1", "v2", "v3"))"#);

    let min_revision = std::env::var(MIN_CHIP_REVISION_ENV)
        .unwrap_or_else(|_| panic!("{MIN_CHIP_REVISION_ENV} is not set"));
    let chip_rev = match min_revision.as_str() {
        "100" => "v1",
        "200" => "v2",
        "300" => "v3",
        other => panic!("{MIN_CHIP_REVISION_ENV} must be 100, 200 or 300, but is {other:?}"),
    };
    println!(r#"cargo:rustc-cfg=chip_rev="{chip_rev}""#);
}
