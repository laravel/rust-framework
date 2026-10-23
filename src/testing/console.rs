use std::ffi::OsString;
use std::future::{Future, IntoFuture};
use std::panic::Location;
use std::pin::Pin;

use crate::Application;
use crate::console::{Answer, ChoiceAnswer, Console, ExpectedKind, ExpectedPrompt, Signal};

/// Invoke registered commands in-process, without installing logging, handling
/// process signals or exporting `.env` into the process environment.
/// Framework commands use the same runner. The built-in `serve` requires the
/// application's binary, but you can test its help here. Other commands
/// perform their normal work, including filesystem writes.
///
/// ```
/// use laravel::console::{Console, clap};
/// use laravel::testing::MakesConsoleRequests;
/// #[derive(clap::Parser)]
/// #[command(name = "greet")]
/// struct Greet { name: String }
/// #[laravel::console::command]
/// impl Greet {
///     async fn handle(self, console: &mut Console) -> laravel::Result<()> {
///         console.line(format!("Hello, {}!", self.name));
///         Ok(())
///     }
/// }
/// let app = laravel::Application::configure()
///     .replace_env(laravel::config::Env::default())
///     .with_commands(|commands, _| { commands.add::<Greet>(); })
///     .create();
/// laravel::testing::__run(async {
///     app.command("greet 'Taylor Otwell'").await
///         .assert_successful()
///         .assert_output_contains("Hello, Taylor Otwell!");
/// });
/// ```
pub trait MakesConsoleRequests {
    /// Run a command line. The method parses quotes and escapes without shell execution,
    /// environment expansion or command substitution.
    #[track_caller]
    fn command(&self, command: &str) -> TestCommand;

    /// Run a command using exact arguments, starting with its command name.
    /// This accepts OS strings, including non-UTF-8 file paths.
    #[track_caller]
    fn command_args<I, S>(&self, arguments: I) -> TestCommand
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>;
}

impl MakesConsoleRequests for Application {
    #[track_caller]
    fn command(&self, command: &str) -> TestCommand {
        let arguments = shlex::split(command)
            .map(|arguments| arguments.into_iter().map(OsString::from).collect())
            .ok_or_else(|| "The command line contains an unmatched quote or escape.".to_owned());

        TestCommand::new(self, arguments)
    }

    #[track_caller]
    fn command_args<I, S>(&self, arguments: I) -> TestCommand
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        TestCommand::new(self, Ok(arguments.into_iter().map(Into::into).collect()))
    }
}

/// A pending command invocation. Await it to boot and execute the command.
#[derive(Debug)]
#[must_use = "a test command does nothing unless awaited"]
pub struct TestCommand {
    application: Application,
    arguments: Result<Vec<OsString>, String>,
    prompts: Vec<ExpectedPrompt>,
    signals: Vec<Signal>,
    location: &'static Location<'static>,
}

impl TestCommand {
    #[track_caller]
    fn new(application: &Application, arguments: Result<Vec<OsString>, String>) -> Self {
        Self {
            application: application.clone(),
            arguments,
            prompts: Vec::new(),
            signals: Vec::new(),
            location: Location::caller(),
        }
    }

    /// Expect a text question and supply its answer, in invocation order.
    /// The test checks every expectation after the command completes.
    #[must_use = "use the returned builder"]
    pub fn expects_question(mut self, question: impl Into<String>, answer: impl Into<String>) -> Self {
        self.prompts.push(ExpectedPrompt {
            question: question.into(),
            kind: ExpectedKind::Text,
            answer: Answer::Text(answer.into()),
        });
        self
    }

    /// Expect a confirmation and supply its answer, in invocation order.
    /// The test checks every expectation after the command completes.
    #[must_use = "use the returned builder"]
    pub fn expects_confirmation(mut self, question: impl Into<String>, answer: bool) -> Self {
        self.prompts.push(ExpectedPrompt {
            question: question.into(),
            kind: ExpectedKind::Confirmation,
            answer: Answer::Confirmation(answer),
        });
        self
    }

    /// Expect a choice and supply one of its typed values, in invocation order.
    /// The test checks every expectation after the command completes.
    /// String literals work with owned and borrowed string menus. Other values
    /// must have the menu's exact type. A wrong type fails with a named diagnostic.
    ///
    /// ```no_run
    /// # async fn example(app: laravel::Application) {
    /// use laravel::testing::MakesConsoleRequests;
    /// #[derive(Clone, PartialEq, Eq)]
    /// enum Environment { Production, Staging }
    /// app.command("setup").expects_choice("Environment?", Environment::Staging)
    ///     .await.assert_successful();
    /// # }
    /// ```
    #[must_use = "use the returned builder"]
    pub fn expects_choice<T: Send + 'static>(mut self, question: impl Into<String>, answer: T) -> Self {
        self.prompts.push(ExpectedPrompt {
            question: question.into(),
            kind: ExpectedKind::Choice,
            answer: Answer::Choice(ChoiceAnswer::new(answer)),
        });
        self
    }

    /// Expect a multiselect and supply its values in invocation order.
    /// Every answer must appear in the command's options, without duplicates.
    /// Use the menu's stored value type, including for an empty iterator. String
    /// literals also work with owned string menus. Convert dynamically borrowed
    /// text to an owned `String`.
    ///
    /// ```no_run
    /// # async fn example(app: laravel::Application) {
    /// use laravel::testing::MakesConsoleRequests;
    /// app.command("setup").expects_multiselect("Roles?", ["editor"]).await.assert_successful();
    /// # }
    /// ```
    #[must_use = "use the returned builder"]
    pub fn expects_multiselect<I, S>(mut self, question: impl Into<String>, answers: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Send + 'static,
    {
        self.prompts.push(ExpectedPrompt {
            question: question.into(),
            kind: ExpectedKind::Multiselect,
            answer: Answer::Multiple(ChoiceAnswer::new(answers.into_iter().collect::<Vec<S>>())),
        });
        self
    }

    /// Expect masked password input and supply its answer in invocation order.
    /// Expectation diagnostics and debug output redact the answer.
    ///
    /// ```no_run
    /// # async fn example(app: laravel::Application) {
    /// use laravel::testing::MakesConsoleRequests;
    /// app.command("login").expects_password("Password?", "test-secret").await.assert_successful();
    /// # }
    /// ```
    #[must_use = "use the returned builder"]
    pub fn expects_password(mut self, question: impl Into<String>, answer: impl Into<String>) -> Self {
        self.prompts.push(ExpectedPrompt {
            question: question.into(),
            kind: ExpectedKind::Password,
            answer: Answer::Secret(answer.into()),
        });
        self
    }

    /// Deliver a simulated signal once a matching trap is registered and the handler yields.
    ///
    /// The test delivers signals in the supplied order, to this invocation only.
    /// It installs no OS handlers and sends no real process signals.
    /// Unused signals fail the test after the command ends.
    ///
    /// ```no_run
    /// # async fn example(app: laravel::Application) {
    /// use laravel::console::Signal;
    /// use laravel::testing::MakesConsoleRequests;
    /// app.command("work").sends_signal(Signal::Interrupt).await.assert_successful();
    /// # }
    /// ```
    #[must_use = "use the returned builder"]
    pub fn sends_signal(mut self, signal: Signal) -> Self {
        self.signals.push(signal);
        self
    }
}

impl IntoFuture for TestCommand {
    type Output = TestCommandResult;
    type IntoFuture = Pin<Box<dyn Future<Output = TestCommandResult> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut console = Console::captured();
            console.expect_prompts(self.prompts);
            console.signals.expect(self.signals);

            let exit_code = self
                .application
                .run_command(OsString::from("app"), self.arguments, &mut console)
                .await;

            let mut unmet = console.unmet_prompts();
            unmet.extend(console.signals.unmet());
            let questions = std::mem::take(&mut console.questions);
            let (output, error_output) = console.into_output();
            let result = TestCommandResult {
                exit_code,
                output,
                error_output,
                questions,
            };

            assert!(
                unmet.is_empty(),
                "{}\n\n{}\n\nat {}",
                unmet.join("\n"),
                result.diagnostics(),
                self.location
            );

            result
        })
    }
}

/// A command's exit status and independently captured stdout and stderr.
#[derive(Debug)]
pub struct TestCommandResult {
    exit_code: u8,
    output: String,
    error_output: String,
    questions: Vec<String>,
}

impl TestCommandResult {
    /// The command's numeric exit status.
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        self.exit_code
    }

    /// The command's stdout, without terminal styling.
    #[must_use]
    pub fn output(&self) -> &str {
        &self.output
    }

    /// The command's stderr, without terminal styling.
    #[must_use]
    pub fn error_output(&self) -> &str {
        &self.error_output
    }

    /// Questions requested by the command, in invocation order.
    /// The list includes prompts answered by defaults or rejected as noninteractive.
    #[must_use]
    pub fn questions(&self) -> &[String] {
        &self.questions
    }

    /// Assert the exact exit status.
    ///
    /// # Panics
    ///
    /// Panics when the status differs, including both output streams in the message.
    #[track_caller]
    pub fn assert_exit_code(&self, expected: u8) -> &Self {
        assert_eq!(self.exit_code, expected, "{}", self.diagnostics());
        self
    }

    /// Assert a successful exit status (`0`).
    ///
    /// # Panics
    ///
    /// Panics when the command failed.
    #[track_caller]
    pub fn assert_successful(&self) -> &Self {
        self.assert_exit_code(0)
    }

    /// Assert any nonzero exit status.
    ///
    /// # Panics
    ///
    /// Panics when the command succeeded, including both output streams in the message.
    #[track_caller]
    pub fn assert_failed(&self) -> &Self {
        assert_ne!(
            self.exit_code,
            0,
            "expected the command to fail\n{}",
            self.diagnostics()
        );
        self
    }

    /// Assert that stdout contains the given text.
    ///
    /// # Panics
    ///
    /// Panics when stdout doesn't contain the text. The panic message includes the exit code and both output streams.
    #[track_caller]
    pub fn assert_output_contains(&self, expected: &str) -> &Self {
        assert!(
            self.output.contains(expected),
            "expected stdout to contain {expected:?}\n{}",
            self.diagnostics()
        );
        self
    }

    /// Assert that stderr contains the given text.
    ///
    /// # Panics
    ///
    /// Panics when stderr doesn't contain the text. The panic message includes the exit code and both output streams.
    #[track_caller]
    pub fn assert_error_output_contains(&self, expected: &str) -> &Self {
        assert!(
            self.error_output.contains(expected),
            "expected stderr to contain {expected:?}\n{}",
            self.diagnostics()
        );
        self
    }

    /// Assert that the command requested a question with this exact text.
    ///
    /// # Panics
    /// Panics when the question was never requested.
    #[track_caller]
    pub fn assert_asked(&self, question: &str) -> &Self {
        assert!(
            self.questions.iter().any(|asked| asked == question),
            "expected question {question:?}; asked: {:?}\n{}",
            self.questions,
            self.diagnostics()
        );
        self
    }

    fn diagnostics(&self) -> String {
        format!(
            "exit code: {}\nstdout:\n{}\nstderr:\n{}",
            self.exit_code, self.output, self.error_output
        )
    }
}
