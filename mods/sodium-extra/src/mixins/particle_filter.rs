fn particle_filter(
    engine: &ParticleEngine,
    options: &ParticleOptions,
    p: [f64; 3],
    override_limiter: bool,
    always_show: bool,
) -> ::core::ops::ControlFlow<()> {
    if engine.requested.is_some() {
        return ::core::ops::ControlFlow::Continue(());
    }
    let c = engine.camera;
    let dx = p[0] - c[0];
    let dy = p[1] - c[1];
    let dz = p[2] - c[2];
    let d2 = dx * dx + dy * dy + dz * dz;
    if !sodium_extra::allow_particle(
        options.ty.name(),
        d2,
        engine.len(),
        override_limiter,
        always_show,
    ) {
        return ::core::ops::ControlFlow::Break(());
    }
    ::core::ops::ControlFlow::Continue(())
}
