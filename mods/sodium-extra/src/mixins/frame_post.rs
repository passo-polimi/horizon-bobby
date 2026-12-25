fn frame_post(game: &mut crate::game::Game<'_>, elapsed: std::time::Duration) {
    crate::game::sodium_extra_bridge::frame_post(game, elapsed);
}
