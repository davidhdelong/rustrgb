use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use rustrgb_vision::{
    bars::{Detector, Settings},
    calibration::{Mesh, Point},
    color::Color,
    processing::render_colors,
    sampling::{Method, SamplingMap, perimeter},
    temporal::{Filter, Timing},
};

fn main() {
    println!("resolution,leds,median_us,p95_us,p99_us");
    for [width, height] in [[640, 480], [1280, 800], [1920, 1080], [1920, 1200]] {
        let frame: Vec<_> = (0..width * height)
            .map(|i| {
                let x = (i % width) as f32 / width as f32;
                let y = (i / width) as f32 / height as f32;
                [x, y, x * y]
            })
            .collect();
        let observations: Vec<_> = (0..11)
            .flat_map(|y| {
                (0..17).map(move |x| {
                    Some(Point {
                        x: x as f32 * (width - 1) as f32 / 16.0,
                        y: y as f32 * (height - 1) as f32 / 10.0,
                    })
                })
            })
            .collect();
        let mesh = Mesh::new(17, 11, [width, height], &observations, 1.0).unwrap();
        for leds in [100, 270, 500, 1000] {
            let short = leds * 9 / 50;
            let long = leds / 2 - short;
            let layout = perimeter([long, short, long, short], 0, true).unwrap();
            let map =
                SamplingMap::new(&mesh, [width, height], &layout, [0.02, 0.06], [8, 4]).unwrap();
            let mut detector = Detector::new(&mesh, Settings::default()).unwrap();
            let profile = Color::default();
            let corrections: Vec<_> = map
                .zones()
                .iter()
                .map(|zone| profile.correction_at(zone.center))
                .collect();
            let mut filter = Filter::new(Timing::default(), leds).unwrap();
            let mut colors = vec![None; leds];
            let mut before = Vec::with_capacity(leds);
            let mut after = Vec::with_capacity(leds);
            let clock = Instant::now();
            let mut timings = Vec::with_capacity(500);
            for frame_number in 0..550u64 {
                let simulated_time = clock + Duration::from_micros(16_667 * frame_number);
                let start = Instant::now();
                assert!(detector.update(simulated_time, black_box(&frame)).is_none());
                map.sample(black_box(&frame), Method::Mean, black_box(&mut colors))
                    .unwrap();
                render_colors(
                    simulated_time,
                    &mut colors,
                    &corrections,
                    &profile,
                    &mut filter,
                    &mut before,
                    &mut after,
                );
                black_box((&before, &after));
                let elapsed = start.elapsed().as_secs_f64() * 1e6;
                if frame_number >= 50 {
                    timings.push(elapsed);
                }
            }
            timings.sort_unstable_by(f64::total_cmp);
            println!(
                "{width}x{height},{leds},{:.2},{:.2},{:.2}",
                timings[249], timings[474], timings[494]
            );
        }
    }
}
