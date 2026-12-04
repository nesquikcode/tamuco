use jiff::ZonedDateTime;

use std::fmt::Display;

const DEFAULT_LOGLEVEL: LogLevel = LogLevel::INFO;

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    VRB,
    DBG,
    INFO,
    WARN,
    ERR,
    CRIT,
}

impl Display for LogLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let levelname: &str = match self {
            LogLevel::VRB => "VERBOSE",
            LogLevel::INFO => "INFO",
            LogLevel::DBG => "DEBUG",
            LogLevel::WARN => "WARN",
            LogLevel::ERR => "ERROR",
            LogLevel::CRIT => "CRIT",
        };
        write!(f, "{}", levelname)
    }
}

pub struct Logger {
    pub name: String,
    pub loglevel: LogLevel,
}

impl Logger {
    pub fn new(name: &str, loglevel: LogLevel) -> Logger {
        Logger {
            name: String::from(name),
            loglevel: loglevel,
        }
    }

    pub fn log(&self, message: &str, loglevel: Option<LogLevel>) {
        let actual_loglevel: LogLevel = match loglevel {
            Some(level) => level,
            None => DEFAULT_LOGLEVEL,
        };
        if actual_loglevel >= *&self.loglevel {
            println!(
                "[{}][{}][{}]: {}",
                ZonedDateTime::now().strftime("%d-%m-%Y/%H:%M:%S"),
                actual_loglevel,
                &self.name,
                message
            );
        }
    }

    pub fn verbose(&self, message: &str) {
        self.log(message, Some(LogLevel::VRB));
    }
    pub fn debug(&self, message: &str) {
        self.log(message, Some(LogLevel::DBG));
    }
    pub fn info(&self, message: &str) {
        self.log(message, Some(LogLevel::INFO));
    }
    pub fn warn(&self, message: &str) {
        self.log(message, Some(LogLevel::WARN));
    }
    pub fn error(&self, message: &str) {
        self.log(message, Some(LogLevel::ERR));
    }
    pub fn critical(&self, message: &str) {
        self.log(message, Some(LogLevel::CRIT));
    }
}
