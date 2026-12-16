use super::*;

#[test]
fn logo_variants_resolve_to_separate_full_size_images() {
    let mut paths = std::collections::HashSet::new();
    let mut images = std::collections::HashSet::new();
    for style in LogoStyle::ALL {
        let asset = logo(style);
        assert!(paths.insert(asset.path), "避免 GPUI 命中旧图标的缓存");
        assert!(images.insert(asset.png), "{style:?} 应有独立的图像");
        let bytes = Assets.load(asset.path).unwrap().expect("应用图标未登记");
        assert!(bytes.as_ref() == asset.png);
        let image = image::load_from_memory(&bytes).unwrap().into_rgba8();
        assert_eq!(image.dimensions(), (1024, 1024));
        assert_eq!(image.get_pixel(0, 0).0[3], 0);
        assert_eq!(image.get_pixel(512, 512).0[3], 255);
    }
}
