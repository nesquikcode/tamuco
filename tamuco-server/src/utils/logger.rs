use chrono::{DateTime, Local};

#[derive(Copy, Clone)]
#[repr(u16)]
enum LogLevel {
    DEBUG = 0,
    INFO = 10,
    WARN = 20,
    ERR = 30,
    CRIT = 50
}

pub struct Logger {
    timeformat: String,
    loglevel: u16
}

impl Logger {
    pub fn new(timeformat: Option<String>, loglevel: Option<u16>) -> Logger {
        Self { timeformat: match timeformat {Some(x) => x, None => "%d-%m-%y %H:%M:%S".to_string()}, loglevel: match loglevel {Some(x) => x, None => 10}}
    }

    fn log(&self, level: LogLevel, msg: &str) {
        if (level as u16) < self.loglevel {return;}
        let level_name: String;
        match level {
            LogLevel::DEBUG => {level_name = String::from("DEBUG")},
            LogLevel::INFO => {level_name = String::from("INFO")},
            LogLevel::WARN => {level_name = String::from("WARN")},
            LogLevel::ERR => {level_name = String::from("ERR")},
            LogLevel::CRIT => {level_name = String::from("CRIT")},
        }
        let time = Local::now().format(&self.timeformat);
        println!("[{}][{}]: {}", time.to_string(), level_name, msg);
    }

    pub fn dbg(&self, msg: &str) {
        self.log(LogLevel::DEBUG, msg);
    }

    pub fn info(&self, msg: &str) {
        self.log(LogLevel::INFO, msg);
    }

    pub fn warn(&self, msg: &str) {
        self.log(LogLevel::WARN, msg);
    }

    pub fn err(&self, msg: &str) {
        self.log(LogLevel::ERR, msg);
    }

    pub fn crit(&self, msg: &str) {
        self.log(LogLevel::CRIT, msg);
    }
}