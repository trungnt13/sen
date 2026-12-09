#[derive(Clone, Copy)]
pub enum AudioTranscript<'a> {
    UserInput {
        turn_id: &'a str,
        text: &'a str,
    },
    ToolOutput {
        call_id: &'a str,
        text: Option<&'a str>,
    },
    StandaloneToolOutput {
        namespace: Option<&'a str>,
        tool_name: &'a str,
        text: Option<&'a str>,
    },
}
