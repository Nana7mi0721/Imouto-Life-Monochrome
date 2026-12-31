use wolf_render::fit_scale;
use wolf_shell::config::WindowRect;
use wolf_shell::window_polish::{clamp_window_rect_to_monitors, MonitorBounds};

#[test]
fn removing_a_larger_left_display_does_not_hide_the_resized_titlebar() {
    let laptop = MonitorBounds {
        x: 0,
        y: 0,
        width: 1366,
        height: 768,
    };
    let external = MonitorBounds {
        x: -3840,
        y: 0,
        width: 3840,
        height: 2160,
    };
    for x in [-2800, -1366, -1365, -1287] {
        let saved = WindowRect {
            x,
            y: 60,
            width: 3072,
            height: 1728,
        };
        assert_eq!(
            clamp_window_rect_to_monitors(saved, &[external, laptop]),
            Some(saved)
        );
        let restored = clamp_window_rect_to_monitors(saved, &[laptop]).unwrap();
        assert_eq!((restored.x, restored.y), (0, 0));
        assert_eq!((restored.width, restored.height), (1366, 768));
        assert_eq!(
            clamp_window_rect_to_monitors(restored, &[laptop]),
            Some(restored)
        );
    }
}

#[test]
fn physical_clicks_survive_dpi_and_fullscreen_size_changes() {
    for (width, height, top, scale) in [
        (1024, 576, 0.0, 1.0),
        (1280, 800, 40.0, 1.25),
        (1536, 864, 0.0, 1.5),
        (3840, 2160, 0.0, 3.75),
        (2048, 1152, 0.0, 2.0),
        (1024, 576, 0.0, 1.0),
    ] {
        let scaler = fit_scale(width, height);
        for [x, y] in [[0, 0], [1023, 575], [512, 288], [1, 574], [1022, 1]] {
            let px = (f64::from(x) + 0.5) * scale;
            let py = (f64::from(y) + 0.5) * scale + top;
            assert_eq!(scaler.game_point(px, py), [x, y]);
        }
        if top > 0.0 {
            assert!(scaler.game_point(640.0, top - 1.0)[1] < 0);
        }
    }
}
