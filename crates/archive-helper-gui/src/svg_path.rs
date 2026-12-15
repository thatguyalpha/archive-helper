use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN,
    D2D1_FILL_MODE_ALTERNATE, D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Factory, ID2D1PathGeometry, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL,
    D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
};
use windows_core::Result;
use windows_numerics::Vector2;

fn vec2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws_comma(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() || b == b',' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek_cmd(&mut self) -> Option<char> {
        self.skip_ws_comma();
        if self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_alphabetic() {
            Some(self.bytes[self.pos] as char)
        } else {
            None
        }
    }

    fn has_number(&mut self) -> bool {
        self.skip_ws_comma();
        if self.pos >= self.bytes.len() {
            return false;
        }
        let b = self.bytes[self.pos];
        b.is_ascii_digit() || b == b'-' || b == b'+' || b == b'.'
    }

    fn next_f32(&mut self) -> Option<f32> {
        self.skip_ws_comma();
        if self.pos >= self.bytes.len() {
            return None;
        }
        let start = self.pos;
        if self.bytes[self.pos] == b'+' || self.bytes[self.pos] == b'-' {
            self.pos += 1;
        }
        let mut saw_dot = false;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_digit() {
                self.pos += 1;
            } else if b == b'.' && !saw_dot {
                saw_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return None;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
    }

    fn next_flag(&mut self) -> Option<i32> {
        self.skip_ws_comma();
        if self.pos >= self.bytes.len() {
            return None;
        }
        let b = self.bytes[self.pos];
        if b == b'0' || b == b'1' {
            self.pos += 1;
            Some((b - b'0') as i32)
        } else {
            None
        }
    }
}

pub fn build_svg_path_geometry(
    factory: &ID2D1Factory,
    d: &str,
) -> Result<ID2D1PathGeometry> {
    unsafe {
        let geom = factory.CreatePathGeometry()?;
        let sink = geom.Open()?;
        sink.SetFillMode(D2D1_FILL_MODE_ALTERNATE);

        let mut p = Parser::new(d);
        let mut cur_x = 0.0f32;
        let mut cur_y = 0.0f32;
        let mut start_x = 0.0f32;
        let mut start_y = 0.0f32;
        let mut figure_open = false;
        let mut last_cmd = '\0';

        loop {
            if let Some(c) = p.peek_cmd() {
                last_cmd = c;
                p.pos += 1;
            } else if !p.has_number() || last_cmd == '\0' {
                break;
            } else if last_cmd == 'M' {
                last_cmd = 'L';
            } else if last_cmd == 'm' {
                last_cmd = 'l';
            }

            match last_cmd {
                'M' | 'm' => {
                    if figure_open {
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        figure_open = false;
                    }
                    let Some(x) = p.next_f32() else { break };
                    let Some(y) = p.next_f32() else { break };
                    if last_cmd == 'm' {
                        cur_x += x;
                        cur_y += y;
                    } else {
                        cur_x = x;
                        cur_y = y;
                    }
                    start_x = cur_x;
                    start_y = cur_y;
                    sink.BeginFigure(vec2(cur_x, cur_y), D2D1_FIGURE_BEGIN_FILLED);
                    figure_open = true;
                }
                'L' | 'l' => {
                    let Some(x) = p.next_f32() else { break };
                    let Some(y) = p.next_f32() else { break };
                    if last_cmd == 'l' {
                        cur_x += x;
                        cur_y += y;
                    } else {
                        cur_x = x;
                        cur_y = y;
                    }
                    sink.AddLine(vec2(cur_x, cur_y));
                }
                'H' | 'h' => {
                    let Some(x) = p.next_f32() else { break };
                    if last_cmd == 'h' {
                        cur_x += x;
                    } else {
                        cur_x = x;
                    }
                    sink.AddLine(vec2(cur_x, cur_y));
                }
                'V' | 'v' => {
                    let Some(y) = p.next_f32() else { break };
                    if last_cmd == 'v' {
                        cur_y += y;
                    } else {
                        cur_y = y;
                    }
                    sink.AddLine(vec2(cur_x, cur_y));
                }
                'C' | 'c' => {
                    let Some(x1) = p.next_f32() else { break };
                    let Some(y1) = p.next_f32() else { break };
                    let Some(x2) = p.next_f32() else { break };
                    let Some(y2) = p.next_f32() else { break };
                    let Some(x) = p.next_f32() else { break };
                    let Some(y) = p.next_f32() else { break };
                    let (p1, p2, p3) = if last_cmd == 'c' {
                        (
                            vec2(cur_x + x1, cur_y + y1),
                            vec2(cur_x + x2, cur_y + y2),
                            vec2(cur_x + x, cur_y + y),
                        )
                    } else {
                        (vec2(x1, y1), vec2(x2, y2), vec2(x, y))
                    };
                    cur_x = p3.X;
                    cur_y = p3.Y;
                    sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                        point1: p1,
                        point2: p2,
                        point3: p3,
                    });
                }
                'A' | 'a' => {
                    let Some(rx) = p.next_f32() else { break };
                    let Some(ry) = p.next_f32() else { break };
                    let Some(rot) = p.next_f32() else { break };
                    let Some(large_arc) = p.next_flag() else { break };
                    let Some(sweep) = p.next_flag() else { break };
                    let Some(x) = p.next_f32() else { break };
                    let Some(y) = p.next_f32() else { break };
                    if last_cmd == 'a' {
                        cur_x += x;
                        cur_y += y;
                    } else {
                        cur_x = x;
                        cur_y = y;
                    }
                    sink.AddArc(&D2D1_ARC_SEGMENT {
                        point: vec2(cur_x, cur_y),
                        size: D2D_SIZE_F {
                            width: rx.abs(),
                            height: ry.abs(),
                        },
                        rotationAngle: rot,
                        sweepDirection: if sweep != 0 {
                            D2D1_SWEEP_DIRECTION_CLOCKWISE
                        } else {
                            D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
                        },
                        arcSize: if large_arc != 0 {
                            D2D1_ARC_SIZE_LARGE
                        } else {
                            D2D1_ARC_SIZE_SMALL
                        },
                    });
                }
                'Z' | 'z' => {
                    if figure_open {
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        figure_open = false;
                        cur_x = start_x;
                        cur_y = start_y;
                    }
                    last_cmd = '\0';
                }
                _ => break,
            }
        }

        if figure_open {
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
        }
        sink.Close()?;
        Ok(geom)
    }
}
