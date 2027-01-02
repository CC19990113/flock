//! Symmetric E5 profile, matching scripts/local-e5-embeddings.py.
//! The fixed pairs contain no user data and are independent of the evaluation sets.
use super::{Engine, Result, normalize};
const ANCHORS: &[(&str, &str)] = &[
    ("请帮我查找相关内容。", "Please help me find relevant information."),
    ("这个问题应该如何解决？", "How should this problem be solved?"),
    ("现有的方案有哪些？", "What approaches are available?"),
    ("以前有相关的记录吗？", "Are there any previous records about this?"),
    ("明天的天气如何？", "What is the weather like tomorrow?"),
    ("我喜欢阅读和运动。", "I like reading and exercise."),
    ("回到家后，我吃了一顿晚饭。", "I had dinner after returning home."),
    ("图书馆位于学校附近。", "The library is near the school."),
];

pub(super) struct Calibration {
    center: Vec<f64>,
    axis: Vec<f64>,
}

impl Calibration {
    pub(super) fn fit(engine: &mut Engine) -> Result<Self> {
        let mut center = vec![0.; engine.dimensions];
        let mut axis = vec![0.; engine.dimensions];
        for &(zh, en) in ANCHORS {
            let a = engine.infer(&format!("query: {zh}"))?;
            let b = engine.infer(&format!("query: {en}"))?;
            for (i, (a, b)) in a.into_iter().zip(b).enumerate() {
                let (a, b) = (f64::from(a), f64::from(b));
                center[i] += (a + b) / (2 * ANCHORS.len()) as f64;
                axis[i] += (a - b) / ANCHORS.len() as f64;
            }
        }
        let norm = axis.iter().map(|x| x*x).sum::<f64>().sqrt().max(1e-12);
        for x in &mut axis { *x /= norm; }
        Ok(Self {center, axis})
    }

    // Remove the common component and the mean translation direction so
    // matching the language alone cannot dominate matching the subject.
    pub(super) fn project(&self, vector: &[f32]) -> Result<Vec<f32>> {
        let centered = vector.iter().zip(&self.center).map(|(&v,c)| f64::from(v)-c);
        let dot = centered.clone().zip(&self.axis).map(|(v,a)| v*a).sum::<f64>();
        let values = centered.zip(&self.axis).map(|(v,a)| (v-dot*a) as f32).collect();
        normalize(values, self.center.len())
    }
}

#[test]
fn translations_retain_the_same_normalized_semantic_component() {
    let c = Calibration {center: vec![0.1, 0., 0.], axis: vec![0., 1., 0.]};
    let zh = c.project(&[0.4, 0.5, 0.4]).unwrap();
    let en = c.project(&[0.4, -0.5, 0.4]).unwrap();
    assert_eq!(zh, en);
    assert_eq!(zh, [0.6, 0., 0.8]);
    assert!(c.project(&[f32::NAN, 0., 0.]).is_err());
}
