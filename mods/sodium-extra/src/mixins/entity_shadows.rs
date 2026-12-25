fn entity_shadows(
    game: &Game<'_>,
    casters: Vec<(DVec3, f32, f32)>,
) -> Vec<(DVec3, f32, f32)> {
    crate::game::sodium_extra_bridge::filter_shadow_casters(game, casters)
}
