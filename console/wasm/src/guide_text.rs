//! Browser-memory index of one user-approved, frozen raster. It describes
//! recognized lines, not buttons or executable phone coordinates.
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct Response {
    width: u32,
    height: u32,
    truncated: bool,
    lines: Vec<Line>,
}

#[derive(Deserialize)]
struct Line {
    text: String,
    confidence: f64,
    #[serde(rename = "imagePolygon")]
    points: [[f64; 2]; 4],
}

pub(crate) struct Index {
    pub width: u32,
    pub height: u32,
    pub partial: bool,
    rows: Vec<(String, String)>,
}

fn normalize(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

impl Index {
    pub fn parse(value: Value, width: u32, height: u32) -> Option<Self> {
        let response: Response = serde_json::from_value(value).ok()?;
        if (width, height) != (response.width, response.height)
            || width.min(height) == 0
            || width.max(height) > 1280
            || response.lines.len() > 512
        {
            return None;
        }
        let mut partial = response.truncated;
        let mut rows = Vec::new();
        for line in response.lines {
            let valid = line
                .points
                .iter()
                .all(|&[x, y]| (0.0..=f64::from(width)).contains(&x) && (0.0..=f64::from(height)).contains(&y));
            let area: f64 = line
                .points
                .iter()
                .zip(line.points.iter().cycle().skip(1))
                .map(|(a, b)| a[0] * b[1] - a[1] * b[0])
                .sum();
            if !valid
                || area.abs() < 2.
                || !(0.5..=1.).contains(&line.confidence)
                || line.text.trim().is_empty()
                || line.text.chars().count() > 2048
            {
                partial = true;
                continue;
            }
            let polygon = line.points.map(|[x, y]| format!("{x},{y}")).join(" ");
            rows.push((normalize(&line.text), polygon));
        }
        Some(Self { width, height, partial, rows })
    }

    /// Search all matching lines, including duplicates. Only polygon numbers
    /// reach the overlay; neither labels nor search terms are interpreted as HTML.
    pub fn matches(&self, query: &str) -> Vec<String> {
        let query = normalize(query);
        if query.is_empty() {
            return vec![];
        }
        self.rows.iter().filter(|(label, _)| label.contains(&query)).map(|(_, polygon)| polygon.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn duplicate_ocr_lines_keep_their_own_geometry_and_ignore_unsafe_results() {
        let row = |text: &str, y: f64, score: f64| json!({"text":text,"confidence":score,"imagePolygon":[[1,y],[48,y],[48,y+8.],[1,y+8.]]});
        let value = json!({"width":100,"height":200,"truncated":false,"lines":[
            row("设置  Phone 123",10.,0.91),row("设置 Phone\n123",40.,0.99),row("设置",199.,0.9),row("设置",50.,0.3)]});
        assert!(Index::parse(value.clone(), 200, 100).is_none());
        let index = Index::parse(value, 100, 200).unwrap();
        assert_eq!((index.width, index.height), (100, 200));
        assert!(index.partial);
        assert_eq!(index.matches("设置"), ["1,10 48,10 48,18 1,18", "1,40 48,40 48,48 1,48"]);
        assert_eq!(index.matches("  PHONE   123  ").len(), 2);
        assert!(index.matches(" ").is_empty());
        assert!(index.matches(".*").is_empty());
    }
}
