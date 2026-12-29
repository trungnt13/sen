//! Resolve a goal, native helper or queued message's saved Daybreak choice once, before its turn starts.
//! The existing turn program then travels with normal and compaction requests.
use super::Enrollment;
use super::SavedIntent;
use super::eligible_owner;
use super::queue::QueuedDaybreak;
use super::queue::QueuedWithoutChoice;
use super::saved_choice;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use codex_login::AuthOwner;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::openai_models::ModelAccessPrograms;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::SavedDaybreakChoice;
use codex_protocol::turn_input::CyberAccessProgram;

const ACCOUNT_CHANGED: &str = "The account for this thread's saved Daybreak choice has changed.";

/// An implicit program stays bound to the account whose choice selected it.
#[derive(Debug)]
pub(crate) struct SavedProgramResolution(Result<AuthOwner, String>, &'static str);

impl SavedProgramResolution {
    pub(crate) fn new(owner: Result<AuthOwner, String>, account_changed: &'static str) -> Self {
        Self(owner, account_changed)
    }

    pub(crate) fn validate(&self) -> CodexResult<&AuthOwner> {
        match &self.0 {
            Ok(owner) if owner.is_current() => Ok(owner),
            Ok(_) => Err(CodexErr::InvalidRequest(self.1.to_owned())),
            Err(error) => Err(CodexErr::InvalidRequest(error.clone())),
        }
    }
}

/// The sending turn's account-bound selection, used only if the child's catalog is missing.
pub(crate) struct InheritedProgram(CyberAccessProgram);

impl InheritedProgram {
    pub(crate) fn from_turn(turn: &TurnContext) -> Option<Self> {
        // Only reuse a selection made from the very intent passed to the child.
        // An explicit override has independent, turn-scoped semantics.
        turn.extension_data.get::<SavedIntent>()?;
        turn.extension_data.get::<SavedProgramResolution>()?;
        turn.cyber_access_program.map(Self)
    }
}

/// A helper resolves automatic choices from saved intent on its own turn.
pub(crate) fn explicit_program_for_agent(turn: &TurnContext) -> Option<CyberAccessProgram> {
    if turn
        .extension_data
        .get::<SavedProgramResolution>()
        .is_some()
    {
        None
    } else {
        turn.cyber_access_program
    }
}

/// Owner at goal or helper admission or immutable queued selection, including an unset choice.
pub(crate) enum DaybreakTurnAdmission {
    Goal(AuthOwner),
    Helper(AuthOwner),
    Queue(Option<QueuedDaybreak>),
}

impl DaybreakTurnAdmission {
    pub(crate) fn for_goal(session: &Session) -> Option<Self> {
        eligible_owner(session).map(Self::Goal)
    }

    pub(crate) fn for_helper(session: &Session) -> Option<Self> {
        let enrollment = session.services.thread_extension_data.get::<Enrollment>()?;
        if *enrollment != Enrollment::NativeHelper {
            return None;
        }
        eligible_owner(session)
            .or_else(|| {
                let inherited = session
                    .services
                    .thread_extension_data
                    .get::<SavedIntent>()?;
                (!inherited.owner.is_current()).then(|| inherited.owner.clone())
            })
            .map(Self::Helper)
    }

    pub(crate) async fn capture_intent(&self, session: &Session, turn: &mut TurnContext) {
        let admitted_owner = match self {
            Self::Goal(owner) | Self::Helper(owner) => owner,
            Self::Queue(Some(snapshot)) => return snapshot.apply(session, turn),
            Self::Queue(None) => {
                turn.extension_data.insert(QueuedWithoutChoice);
                return;
            }
        };
        let mut fallback = None;
        if !super::supported_config(&turn.config)
            || !codex_model_provider::provider_uses_first_party_auth_path(turn.provider.info())
        {
            return;
        }
        // Only goals follow the user-selected model's Daybreak requirement.
        let programs = turn.model_info().available_access_programs.as_ref();
        let required = matches!(self, Self::Goal(_))
            && programs.is_some_and(ModelAccessPrograms::requires_daybreak);
        let (choice, owner) = match saved_choice(session).await {
            Ok(_) if required => (Ok(SavedDaybreakChoice::On), admitted_owner.clone()),
            Ok(Some(enabled)) => (
                Ok(SavedDaybreakChoice::from(Some(enabled))),
                admitted_owner.clone(),
            ),
            Ok(None) => {
                let Some(inherited) = session.services.thread_extension_data.get::<SavedIntent>()
                else {
                    return;
                };
                if turn.model_info().available_access_programs.is_none() {
                    fallback = session
                        .services
                        .thread_extension_data
                        .get::<InheritedProgram>()
                        .map(|program| program.0);
                }
                (inherited.choice.clone(), inherited.owner.clone())
            }
            Err(_) if turn.cyber_access_program.is_some() => return,
            Err(error) => (Err(error), admitted_owner.clone()),
        };
        if turn.cyber_access_program.is_none() {
            let resolution = if &owner != admitted_owner
                || eligible_owner(session).as_ref() != Some(admitted_owner)
            {
                Err(ACCOUNT_CHANGED.to_owned())
            } else {
                choice
                    .clone()
                    .and_then(|choice| select_program(turn.model_info(), choice))
            };
            let bound_owner = resolution.map(|program| {
                turn.cyber_access_program = program.or(fallback);
                owner.clone()
            });
            turn.extension_data
                .insert(SavedProgramResolution::new(bound_owner, ACCOUNT_CHANGED));
        }
        // A goal's saved choice follows its own children even on an opted-out root.
        // Do not change the thread's enrollment for later foreground turns.
        if matches!(self, Self::Goal(_)) {
            turn.extension_data.insert(Enrollment::Root);
        }
        turn.extension_data.insert(SavedIntent { choice, owner });
    }
}

pub(super) fn select_program(
    model: &ModelInfo,
    choice: SavedDaybreakChoice,
) -> Result<Option<CyberAccessProgram>, String> {
    let Some(programs) = model
        .available_access_programs
        .as_ref()
        .filter(|p| !p.cyber.is_empty())
    else {
        // Omitting the program can enable Daybreak on the server even when the user chose Off.
        return Ok((choice == SavedDaybreakChoice::Off).then_some(CyberAccessProgram::Standard));
    };
    match (choice, programs.select_saved(choice)) {
        (_, Some(program)) => Ok(Some(program)),
        (SavedDaybreakChoice::On, None) => Ok(programs.standard()),
        (SavedDaybreakChoice::Off, None) => Err(format!(
            "Model {} does not advertise Standard. Choose a model that supports turning Daybreak off.",
            model.slug
        )),
        (SavedDaybreakChoice::Unset, None) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_metadata_and_unset_choice_preserve_implicit_selection() {
        let mut model = codex_models_manager::bundled_models_response()
            .unwrap()
            .models
            .remove(0);
        model.available_access_programs = None;
        assert_eq!(
            select_program(&model, SavedDaybreakChoice::Off),
            Ok(Some(CyberAccessProgram::Standard))
        );
        model.available_access_programs = Some(ModelAccessPrograms {
            cyber: vec![CyberAccessProgram::DaybreakRed],
            daybreak_availability: Default::default(),
            has_unknown_cyber_programs: false,
        });
        assert_eq!(select_program(&model, SavedDaybreakChoice::Unset), Ok(None));
        assert!(
            select_program(&model, SavedDaybreakChoice::Off)
                .unwrap_err()
                .contains("does not advertise Standard")
        );
    }
}
