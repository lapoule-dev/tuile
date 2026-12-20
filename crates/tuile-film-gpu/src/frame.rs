// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

use glam::{DVec3, Mat4, Vec3};
use tuile_film::{FrameCamera, Look};

/// `Frame` in `common.wgsl`, byte for byte.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct FrameUniform {
    pub view_proj: [[f32; 4]; 4],
    pub right: [f32; 4],
    pub up: [f32; 4],
    pub fwd: [f32; 4],
    pub world: [f32; 4],
    pub sun: [f32; 4],
    pub to_sun: [f32; 4],
    pub size: [u32; 4],
    /// Eye-relative world to the sun's map: see [`SunView`].
    pub sun_view_proj: [[f32; 4]; 4],
    /// x: how much of the sun a shadow takes, 0 for no shadows at all;
    /// y: a texel of the map on the ground, in metres; z: its side, in
    /// texels; w: how far from the eye shadows reach, in metres.
    pub shadow: [f32; 4],
    /// x: extinction at the eye, per metre; y: one over the scale height;
    /// z: one over twice the eye's distance from the Earth's centre;
    /// w: whether there is air at all.
    pub haze: [f32; 4],
    /// xyz: up at the eye.
    pub local_up: [f32; 4],
    pub horizon: [f32; 4],
    pub zenith: [f32; 4],
    /// xyz: the white balance ([`Look::white_balance`]); w: where the
    /// roll-off of highlights begins ([`Look::highlight_knee`]).
    pub white_balance: [f32; 4],
    /// xyz: from the eye's lattice point to the eye, which every tile adds
    /// after its offset (`tuile_core::stitch::placed`).
    pub fine: [f32; 4],
    /// xyz: the Earth's centre from the eye, what the local vertical of an
    /// unlit surface is taken from; w: unused.
    pub earth: [f32; 4],
}

/// The sun's view of a frame and how far its shadows reach: shared with
/// the viewer ([`tuile_core::sun_map`]).
pub use tuile_core::sun_map::{shadow_reach, SunView};

impl FrameUniform {
    pub fn new(camera: &FrameCamera, look: &Look, size: [u32; 4]) -> Self {
        // The view matrix is a pure rotation whose rows are the camera's
        // right, up and backward axes; the projection's diagonal holds
        // 1/tan(fovy/2), over the aspect for x. A pixel's ray is then
        // `fwd + x·right + y·up` for its NDC x, y.
        //
        // A frustum shifted off its axis — each eye of a stereo pair — has
        // its window's centre off the view axis: the projection's third
        // column says by how much, and `fwd` is aimed at that centre.
        let v = camera.view;
        let p = camera.projection;
        let right = v.row(0).truncate() / p.x_axis.x;
        let up = v.row(1).truncate() / p.y_axis.y;
        let fwd = -v.row(2).truncate() + right * p.z_axis.x + up * p.z_axis.y;
        // The closed-form air, unless the physical atmosphere stands in its
        // place.
        let air = look
            .haze
            .filter(|_| look.atmosphere.is_none())
            .map(|haze| (haze, haze.at(camera.eye)));
        Self {
            view_proj: camera.view_projection().to_cols_array_2d(),
            right: right.extend(0.0).to_array(),
            up: up.extend(0.0).to_array(),
            fwd: fwd.extend(0.0).to_array(),
            world: look.world.extend(look.exposure_scale()).to_array(),
            sun: look.sun.extend(look.contrast).to_array(),
            to_sun: look.to_sun.extend(look.saturation).to_array(),
            size,
            // No sun's view until one is fitted: no shadow.
            sun_view_proj: Mat4::IDENTITY.to_cols_array_2d(),
            shadow: [0.0; 4],
            haze: air.map_or([0.0; 4], |(_, at)| {
                [at.density, at.per_height, at.curve, 1.0]
            }),
            // `w` is the probe of holes, set by the renderer when asked.
            local_up: air.map_or([0.0; 4], |(_, at)| at.up.extend(0.0).to_array()),
            horizon: air.map_or([0.0; 4], |(haze, _)| haze.horizon.extend(0.0).to_array()),
            zenith: air.map_or([0.0; 4], |(haze, _)| haze.zenith.extend(0.0).to_array()),
            white_balance: look.white_balance.extend(look.highlight_knee).to_array(),
            fine: tuile_core::stitch::placed(DVec3::ZERO, camera.eye)
                .1
                .extend(0.0)
                .to_array(),
            // Narrowed after the f64 negation: a direction from it is good
            // to a part in ten million.
            earth: (-camera.eye).as_vec3().extend(0.0).to_array(),
        }
    }

    /// With the frame's shadows: `strength` of the sun taken away where
    /// `sun`'s map, `side` texels across, finds ground before it.
    pub fn shadowed(mut self, sun: &SunView, strength: f32, side: u32) -> Self {
        self.sun_view_proj = sun.view_proj.to_cols_array_2d();
        self.shadow = [strength.clamp(0.0, 1.0), sun.texel, side as f32, sun.reach];
        self
    }

    /// Unit rays that bound what the camera sees: its four corners, the
    /// middles of its four edges, and its centre.
    pub fn bounding_rays(&self) -> [Vec3; 9] {
        let axis = |v: [f32; 4]| Vec3::new(v[0], v[1], v[2]);
        let (right, up, fwd) = (axis(self.right), axis(self.up), axis(self.fwd));
        let mut rays = [Vec3::ZERO; 9];
        for (ray, at) in rays.iter_mut().zip(0..9) {
            let (x, y) = ((at % 3) as f32 - 1.0, (at / 3) as f32 - 1.0);
            *ray = (fwd + x * right + y * up).normalize();
        }
        rays
    }
}

/// `TileFrame` in `common.wgsl`, byte for byte.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct TileFrame {
    pub offset: [f32; 3],
    pub flags: u32,
    pub factor: [f32; 4],
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec4Swizzles;
    use tuile_film::BakedView;

    const EYE: DVec3 = DVec3::new(6_379_137.0, 10.0, 20.0);

    /// A frame draws tiles all the way round the Earth. The map is fitted
    /// to what the camera sees within reach, not to them: its texel is the
    /// reach's, whatever else is drawn — and the near ground is still in it.
    #[test]
    fn the_far_side_of_the_earth_does_not_coarsen_the_map() {
        let to_sun = Vec3::new(0.6, 0.2, 0.7);
        let u = FrameUniform::new(
            &FrameCamera::of(
                &BakedView {
                    position: EYE.to_array(),
                    direction: [-1.0, 0.3, 0.0],
                    up: [0.0, 0.0, 1.0],
                    viewport_px: [1920.0, 1080.0],
                    fovy_rad: 0.8,
                },
                16.0 / 9.0,
            ),
            &Look::default(),
            [1920, 1080, 1, 0],
        );
        let rays = u.bounding_rays();
        let reach = shadow_reach(1000.0);
        assert_eq!(reach, 16_000.0);
        // The ground under the eye, and half the planet.
        let near = (DVec3::new(-1000.0, 300.0, 0.0), 2000.0);
        let planet = (DVec3::new(-6_379_137.0, 0.0, 0.0), 6_400_000.0);
        let sun = SunView::fitted(to_sun, EYE, [near, planet].into_iter(), &rays, reach, 4096)
            .expect("a view");
        assert!(
            sun.texel < 2.5 * 16_000.0 / 4096.0,
            "{} m a texel",
            sun.texel
        );
        // A point on the ground straight ahead is on the map, between its
        // planes.
        let ahead = (rays[4] * 1200.0).as_dvec3();
        let clip = sun.view_proj.project_point3(ahead.as_vec3());
        assert!(clip.abs().max_element() <= 1.0 && clip.z >= 0.0, "{clip}");
        assert_eq!(shadow_reach(10.0), 4_000.0);
    }

    /// The ray the resolve builds for a pixel must pass through the point the
    /// raster projected to that pixel — or barycentrics come out of the wrong
    /// triangle's plane.
    #[test]
    fn a_pixel_ray_goes_through_what_projects_there() {
        let view = BakedView {
            position: [7_000_000.0, 10.0, 20.0],
            direction: [-1.0, 0.2, 0.1],
            up: [0.0, 0.0, 1.0],
            viewport_px: [1920.0, 1080.0],
            fovy_rad: 0.9,
        };
        let cam = FrameCamera::of(&view, 16.0 / 9.0);
        let u = FrameUniform::new(&cam, &Look::default(), [1920, 1080, 1, 0]);
        let point = Vec3::new(-3000.0, 900.0, -400.0);
        let clip = cam.view_projection() * point.extend(1.0);
        let ndc = clip.xy() / clip.w;
        let ray = Vec3::from_slice(&u.fwd)
            + ndc.x * Vec3::from_slice(&u.right)
            + ndc.y * Vec3::from_slice(&u.up);
        let angle = ray.normalize().angle_between(point.normalize());
        assert!(angle < 1e-5, "{angle}");
    }

    /// The same, for each eye of a stereo pair: its frustum is shifted off
    /// its axis, and a ray built as if it were not misses its pixel by the
    /// shift — the resolve would texture the wrong triangle.
    #[test]
    fn an_eye_s_pixel_ray_goes_through_what_projects_there() {
        let view = BakedView {
            position: [7_000_000.0, 10.0, 20.0],
            direction: [-1.0, 0.2, 0.1],
            up: [0.0, 0.0, 1.0],
            viewport_px: [1920.0, 1080.0],
            fovy_rad: 0.9,
        };
        let centre = FrameCamera::of(&view, 16.0 / 9.0);
        let pair = tuile_film::Stereo::default().eyes(&centre);
        for eye in tuile_film::Eye::BOTH {
            let cam = centre.eye(&pair, eye);
            let u = FrameUniform::new(&cam, &Look::default(), [1920, 1080, 1, 0]);
            for point in [
                Vec3::new(-3000.0, 900.0, -400.0),
                Vec3::new(-800.0, -300.0, 100.0),
            ] {
                let clip = cam.view_projection() * point.extend(1.0);
                let ndc = clip.xy() / clip.w;
                let ray = Vec3::from_slice(&u.fwd)
                    + ndc.x * Vec3::from_slice(&u.right)
                    + ndc.y * Vec3::from_slice(&u.up);
                let angle = ray.normalize().angle_between(point.normalize());
                assert!(angle < 1e-5, "{eye:?}: {angle}");
            }
        }
    }
}
