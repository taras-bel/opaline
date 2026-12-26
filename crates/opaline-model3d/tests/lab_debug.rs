#[test]
fn debug_steps() {
    use opaline_game3d::lab::*;
    use rapier3d::prelude::*;
    let mut world = sim::world();
    let object = LabObject::new([0.6, 0.6, 0.6], 18.0);
    let start = rapier3d::math::Vector::new(0.0, 0.3 + 0.5, 0.0);
    let handle = sim::place(&mut world, &object, start);
    for i in 0..10 {
        step(&mut world);
        let b = &world.bodies[handle];
        eprintln!("step {}: y={:.4} linvel={:?} gravity={:?}", i, b.translation().y, b.linvel(), world.gravity);
    }
}
