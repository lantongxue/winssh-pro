use super::*;

#[test]
fn land_dots_generates_reasonable_world_matrix() {
    let dots = land_dots();
    assert!(
        dots.len() > 500 && dots.len() < 1200,
        "got {} dots",
        dots.len()
    );
    for &(nx, ny) in dots {
        assert!((0.0..=1.0).contains(&nx));
        assert!((0.0..=1.0).contains(&ny));
    }
}

#[test]
fn project_norm_places_known_cities_in_expected_quadrants() {
    let (tokyo_x, tokyo_y) = project_norm(139.7, 35.7);
    assert!(tokyo_x > 0.8 && tokyo_y < 0.4);

    let (ny_x, ny_y) = project_norm(-74.0, 40.7);
    assert!(ny_x < 0.35 && ny_y < 0.35);

    let (syd_x, syd_y) = project_norm(151.2, -33.9);
    assert!(syd_x > 0.85 && syd_y > 0.75);
}
