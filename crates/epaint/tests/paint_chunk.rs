use std::sync::Arc;

use emath::{Rect, TSTransform, pos2, vec2};
use epaint::{
    ClippedPrimitive, ClippedShape, Color32, Primitive, Shape, TessellationOptions, Tessellator,
    TextureId,
};

fn render(shapes: Vec<ClippedShape>, parallel: bool) -> Vec<ClippedPrimitive> {
    let options = TessellationOptions {
        parallel_tessellation: parallel,
        ..Default::default()
    };
    Tessellator::new(1.25, options, [1024, 1024], vec![]).tessellate_shapes(shapes)
}

fn assert_same(left: &[ClippedPrimitive], right: &[ClippedPrimitive]) {
    assert_eq!(left.len(), right.len(), "draw-call order and batching");
    for (left, right) in core::iter::zip(left, right) {
        assert_eq!(
            left.clip_rect, right.clip_rect,
            "retained paint preserves clip_rect"
        );
        match (&left.primitive, &right.primitive) {
            (Primitive::Mesh(left), Primitive::Mesh(right)) => {
                assert_eq!(
                    left.texture_id, right.texture_id,
                    "retained paint preserves texture_id"
                );
                assert_eq!(
                    left.indices, right.indices,
                    "retained paint preserves indices"
                );
                assert_eq!(
                    left.vertices, right.vertices,
                    "retained paint preserves vertices"
                );
            }
            _ => panic!("this fixture contains only geometry"),
        }
    }
}

fn fixture() -> Vec<ClippedShape> {
    let clip = Rect::from_min_max(pos2(5.0, 7.0), pos2(95.0, 87.0));
    let rect = Rect::from_min_max(pos2(1.25, 2.5), pos2(75.75, 62.25));
    let mut after_rounding = ClippedShape::new(clip, Shape::rect_filled(rect, 4.0, Color32::BLUE));
    after_rounding.transform_after_tessellation = TSTransform::from_translation(vec2(3.5, 2.25));
    vec![
        ClippedShape::new(
            clip,
            Shape::circle_filled(pos2(30.25, 20.5), 17.5, Color32::RED),
        ),
        after_rounding,
        ClippedShape::new(
            clip.shrink(8.0),
            Shape::image(
                TextureId::User(3),
                rect,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            ),
        ),
    ]
}

#[test]
fn shared_paint_preserves_clips_textures_transform_and_order() {
    let plain = fixture();
    let chunk = ClippedShape::new(Rect::EVERYTHING, Shape::PaintChunk(plain.clone().into()));
    let prefix = ClippedShape::new(
        Rect::EVERYTHING,
        Shape::rect_filled(
            Rect::from_min_max(pos2(0.0, 0.0), pos2(8.0, 8.0)),
            0.0,
            Color32::GREEN,
        ),
    );
    for parallel in [false, true] {
        let mut expected = vec![prefix.clone()];
        expected.extend(plain.clone());
        expected.push(prefix.clone());
        let expected = render(expected, parallel);
        assert_same(
            &expected,
            &render(
                vec![prefix.clone(), chunk.clone(), prefix.clone()],
                parallel,
            ),
        );
        // The parallel path must not turn a multi-clip chunk nested inside a
        // large Shape::Vec into one mesh with a single clip or texture.
        let mut group = vec![Shape::Noop; 4];
        group.push(chunk.shape.clone());
        let nested = ClippedShape::new(Rect::EVERYTHING, Shape::Vec(group));
        assert_same(
            &expected,
            &render(vec![prefix.clone(), nested, prefix.clone()], parallel),
        );
    }
}

#[test]
fn nested_chunks_apply_the_outer_clip_and_transform_after_rounding() {
    let plain = fixture();
    let clip = Rect::from_min_max(pos2(20.0, 18.0), pos2(80.0, 76.0));
    let transform =
        TSTransform::from_translation(vec2(11.5, 7.25)) * TSTransform::from_scaling(1.5);
    let expected: Vec<_> = plain
        .iter()
        .map(|child| ClippedShape {
            clip_rect: clip.intersect(transform * child.clip_rect),
            shape: child.shape.clone(),
            transform_after_tessellation: transform * child.transform_after_tessellation,
        })
        .collect();
    let inner = ClippedShape::new(Rect::EVERYTHING, Shape::PaintChunk(plain.into()));
    let nested = ClippedShape {
        clip_rect: clip,
        shape: Shape::PaintChunk(Arc::from([inner])),
        transform_after_tessellation: transform,
    };
    assert_same(&render(expected, true), &render(vec![nested], true));
}

#[test]
fn transforming_a_shared_chunk_does_not_change_other_replays() {
    let plain = fixture();
    let original = ClippedShape::new(Rect::EVERYTHING, Shape::PaintChunk(plain.clone().into()));
    let transform = TSTransform::from_translation(vec2(12.0, -4.0));
    let mut changed = original.clone();
    changed.transform(transform);
    let expected = plain
        .iter()
        .cloned()
        .map(|mut clipped| {
            clipped.transform(transform);
            clipped
        })
        .collect();
    assert_same(&render(expected, false), &render(vec![changed], false));
    assert_same(&render(plain, false), &render(vec![original], false));
}

#[test]
fn fully_clipped_children_do_not_expand_the_chunks_visual_bounds() {
    let visible = Shape::rect_filled(
        Rect::from_min_max(pos2(10.0, 10.0), pos2(20.0, 20.0)),
        0.0,
        Color32::RED,
    );
    let expected = visible.visual_bounding_rect();
    let hidden = ClippedShape::new(
        Rect::from_min_max(pos2(200.0, 200.0), pos2(220.0, 220.0)),
        Shape::rect_filled(
            Rect::from_min_max(pos2(100.0, 100.0), pos2(120.0, 120.0)),
            0.0,
            Color32::BLUE,
        ),
    );
    let chunk = Shape::PaintChunk(Arc::from([
        ClippedShape::new(Rect::EVERYTHING, visible),
        hidden,
    ]));
    assert_eq!(
        chunk.visual_bounding_rect(),
        expected,
        "fully clipped children do not expand visible bounds"
    );
}
