#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadProductUpdate {
    Set(String),
    Clear,
}
