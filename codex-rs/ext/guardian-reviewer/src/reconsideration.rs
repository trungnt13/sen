#[derive(Clone, Debug, Default)]
pub struct ReviewResponseSelection {
    reconsider_denials: bool,
}

impl ReviewResponseSelection {
    pub fn new(reconsider_denials: bool) -> Self {
        Self { reconsider_denials }
    }

    pub fn reconsider_denials(&self) -> bool {
        self.reconsider_denials
    }
}
