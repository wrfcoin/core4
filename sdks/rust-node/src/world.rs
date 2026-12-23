//! The clock and the network, in one place so that tests can stand in for both.

use std::time::{Duration, Instant};

use serde_json::Value;
use ureq::{Agent, Body};

pub(crate) struct Answer {
    pub status: u16,
    pub request_id: Option<String>,
    /// `None` when the answer is not JSON.
    pub body: Option<Value>,
}

pub(crate) trait World: Send + Sync {
    fn now(&self) -> Duration;
    fn sleep(&self, time: Duration);
    /// POSTs `body`, or GETs without one. An error is the reason why there is no answer.
    fn send(&self, url: &str, token: Option<&str>, body: Option<&Value>) -> Result<Answer, String>;
}

pub(crate) struct Real {
    start: Instant,
    agent: Agent,
}

impl Real {
    pub fn new(timeout: Duration) -> Self {
        let agent = Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .max_redirects(0) // a redirect could carry the token or a transfer to another host
            .proxy(None) // so could a proxy taken from the environment
            .build()
            .into();
        Real {
            start: Instant::now(),
            agent,
        }
    }
}

impl World for Real {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn sleep(&self, time: Duration) {
        std::thread::sleep(time);
    }

    fn send(&self, url: &str, token: Option<&str>, body: Option<&Value>) -> Result<Answer, String> {
        let bearer = token.map(|token| format!("Bearer {token}"));
        let sent = match body {
            Some(body) => {
                let mut request = self.agent.post(url);
                if let Some(bearer) = &bearer {
                    request = request.header("authorization", bearer);
                }
                request.send_json(body)
            },
            None => {
                let mut request = self.agent.get(url);
                if let Some(bearer) = &bearer {
                    request = request.header("authorization", bearer);
                }
                request.call()
            },
        };
        let mut response: ureq::http::Response<Body> = sent.map_err(|error| error.to_string())?;
        let request_id = response.headers().get("x-request-id");
        Ok(Answer {
            status: response.status().as_u16(),
            request_id: request_id
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
            body: response.body_mut().read_json().ok(),
        })
    }
}
