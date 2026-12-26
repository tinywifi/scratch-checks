use crate::http::{Body, HttpError, PROGRAM, SILENCE};
use block2::DynBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{
    NSData, NSError, NSHTTPURLResponse, NSMutableURLRequest, NSObjectProtocol, NSString, NSURL,
    NSURLErrorTimedOut, NSURLRequest, NSURLResponse, NSURLSession, NSURLSessionConfiguration,
    NSURLSessionDataDelegate, NSURLSessionDataTask, NSURLSessionDelegate,
    NSURLSessionResponseDisposition, NSURLSessionTask, NSURLSessionTaskDelegate,
};
use std::ptr::null_mut;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

// How many pieces may wait for a slow disk before the download is held back.
const WAITING: usize = 4;

enum Step {
    Status(u32),
    Data(Vec<u8>),
    Done(Result<(), HttpError>),
}

define_class!(
    // SAFETY: NSObject has no subclassing rules, and the class has no Drop.
    #[unsafe(super(NSObject))]
    #[name = "HoardlingHttpDelegate"]
    #[ivars = SyncSender<Step>]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSURLSessionDelegate for Delegate {}

    unsafe impl NSURLSessionTaskDelegate for Delegate {
        #[unsafe(method(URLSession:task:willPerformHTTPRedirection:newRequest:completionHandler:))]
        fn redirected(
            &self,
            _session: &NSURLSession,
            task: &NSURLSessionTask,
            _response: &NSHTTPURLResponse,
            request: &NSURLRequest,
            follow: &DynBlock<dyn Fn(*mut NSURLRequest)>,
        ) {
            // Only tests start from plain http. A missing address is refused.
            let first = task.originalRequest().and_then(|first| first.URL());
            if has_scheme(request.URL(), "https") || has_scheme(first, "http") {
                follow.call((std::ptr::from_ref(request).cast_mut(),));
            } else {
                self.send(Step::Done(Err(HttpError::Redirect)));
                follow.call((null_mut(),));
            }
        }

        #[unsafe(method(URLSession:task:didCompleteWithError:))]
        fn completed(
            &self,
            _session: &NSURLSession,
            _task: &NSURLSessionTask,
            error: Option<&NSError>,
        ) {
            self.send(Step::Done(error.map_or(Ok(()), |e| Err(http_error(e)))));
        }
    }

    unsafe impl NSURLSessionDataDelegate for Delegate {
        #[unsafe(method(URLSession:dataTask:didReceiveResponse:completionHandler:))]
        fn answered(
            &self,
            _session: &NSURLSession,
            _task: &NSURLSessionDataTask,
            response: &NSURLResponse,
            proceed: &DynBlock<dyn Fn(NSURLSessionResponseDisposition)>,
        ) {
            let status = response
                .downcast_ref::<NSHTTPURLResponse>()
                .and_then(|r| u32::try_from(r.statusCode()).ok());
            self.send(Step::Status(status.unwrap_or(0)));
            proceed.call((NSURLSessionResponseDisposition::Allow,));
        }

        #[unsafe(method(URLSession:dataTask:didReceiveData:))]
        fn received(&self, _session: &NSURLSession, _task: &NSURLSessionDataTask, data: &NSData) {
            self.send(Step::Data(data.to_vec()));
        }
    }
);

impl Delegate {
    fn new(steps: SyncSender<Step>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(steps);
        // SAFETY: a plain NSObject init.
        unsafe { msg_send![super(this), init] }
    }

    // Fails once the caller has given up, and then there is nobody to tell.
    fn send(&self, step: Step) {
        let _ = self.ivars().send(step);
    }
}

pub(crate) fn fetch(url: &str, limit: Duration, body: &mut Body) -> Result<(), HttpError> {
    autoreleasepool(|_| {
        let request = request(url)?;
        let (steps, inbox) = sync_channel(WAITING);
        let delegate = Delegate::new(steps);
        // SAFETY: with no queue given, the session makes a serial one of its own.
        let session = unsafe {
            NSURLSession::sessionWithConfiguration_delegate_delegateQueue(
                &configuration(),
                Some(ProtocolObject::from_ref(&*delegate)),
                None,
            )
        };
        session.dataTaskWithRequest(&request).resume();
        let result = receive(inbox, Instant::now() + limit, body);
        // The session keeps its delegate and its connection until told to stop.
        session.invalidateAndCancel();
        result
    })
}

fn configuration() -> Retained<NSURLSessionConfiguration> {
    let configuration = NSURLSessionConfiguration::ephemeralSessionConfiguration();
    configuration.setHTTPShouldSetCookies(false);
    configuration.setHTTPCookieStorage(None);
    configuration.setURLCredentialStorage(None);
    configuration.setURLCache(None);
    configuration.setTimeoutIntervalForRequest(SILENCE.as_secs_f64());
    configuration
}

fn request(url: &str) -> Result<Retained<NSMutableURLRequest>, HttpError> {
    let url = NSURL::URLWithString(&NSString::from_str(url))
        .ok_or_else(|| HttpError::Failed("the address is not valid".into()))?;
    let request = NSMutableURLRequest::requestWithURL(&url);
    // Left alone, these name the system version and the user's languages.
    for (name, value) in [
        ("User-Agent", PROGRAM),
        ("Accept-Language", "*/*"),
        ("Accept-Encoding", "identity"),
    ] {
        request.setValue_forHTTPHeaderField(
            Some(&NSString::from_str(value)),
            &NSString::from_str(name),
        );
    }
    Ok(request)
}

fn receive(inbox: Receiver<Step>, deadline: Instant, body: &mut Body) -> Result<(), HttpError> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(HttpError::Timeout);
        }
        match inbox.recv_timeout(left) {
            Ok(Step::Status(200)) => {}
            Ok(Step::Status(code)) => return Err(HttpError::Status(code)),
            Ok(Step::Data(bytes)) => body.push(&bytes)?,
            Ok(Step::Done(result)) => return result,
            Err(RecvTimeoutError::Timeout) => return Err(HttpError::Timeout),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(HttpError::Failed("the request was dropped".into()));
            }
        }
    }
}

fn has_scheme(url: Option<Retained<NSURL>>, wanted: &str) -> bool {
    url.and_then(|url| url.scheme())
        .is_some_and(|scheme| scheme.to_string().eq_ignore_ascii_case(wanted))
}

fn http_error(error: &NSError) -> HttpError {
    if error.code() == NSURLErrorTimedOut {
        HttpError::Timeout
    } else {
        HttpError::Failed(error.localizedDescription().to_string())
    }
}
