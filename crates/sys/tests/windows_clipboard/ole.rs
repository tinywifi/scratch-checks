//! Another program that copies with OLE and delivers when it is told to. The tests of the app use it
//! too.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::vec;

/// Delivers everything that is still promised, as programs do that want their copy to outlive them.
pub const DELIVER: &str = "[void][Test.Ole]::OleFlushClipboard()";

/// Copies a text. `at_once` delivers it in the same step.
pub fn text(text: &str, at_once: bool) -> String {
    format!("[System.Windows.Forms.Clipboard]::SetDataObject('{text}', ${at_once})")
}

/// The smallest copy there is with OLE, which raises the number the least.
#[allow(
    dead_code,
    reason = "the tests of the app copy only what they can read"
)]
pub fn one_format(at_once: bool) -> String {
    format!(
        "[System.Windows.Forms.Clipboard]::SetDataObject(\
         (New-Object System.Windows.Forms.DataObject 'Hoardling.Test', 'second'), ${at_once})"
    )
}

/// Copies a text, also as HTML and RTF, and a picture.
pub fn all_kinds(text: &str, at_once: bool) -> String {
    format!(
        "$data = New-Object System.Windows.Forms.DataObject; \
         $data.SetText('{text}'); \
         $data.SetText('<html><body><!--StartFragment--><b>{text}</b><!--EndFragment--></body></html>', 'Html'); \
         $data.SetText('{{\\rtf1 {text}}}', 'Rtf'); \
         $data.SetImage((New-Object System.Drawing.Bitmap 4, 4)); \
         [System.Windows.Forms.Clipboard]::SetDataObject($data, ${at_once})"
    )
}

pub struct Program {
    pub child: Child,
    done: Receiver<String>,
    /// It goes on to the next step when the next one of these is deleted.
    waits: vec::IntoIter<tempfile::TempPath>,
}

impl Program {
    /// Does the first of these steps. After the last one it waits as well, and then it ends.
    pub fn start(steps: &[&str]) -> Program {
        let mut script = String::from(
            "Add-Type -AssemblyName System.Windows.Forms, System.Drawing; \
             Add-Type -Namespace Test -Name Ole -MemberDefinition \
             '[DllImport(\"ole32.dll\")] public static extern int OleFlushClipboard();'; ",
        );
        let mut waits = Vec::new();
        for step in steps {
            let wait = tempfile::NamedTempFile::new().unwrap().into_temp_path();
            script += &format!(
                "{step}; [Console]::Out.WriteLine('done'); while (Test-Path '{}') {{ \
                 [System.Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 10 }}; ",
                wait.display(),
            );
            waits.push(wait);
        }
        let mut child = Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", &script])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let (send, done) = mpsc::channel();
        thread::spawn(move || {
            lines
                .map_while(Result::ok)
                .try_for_each(|line| send.send(line))
        });
        Program {
            child,
            done,
            waits: waits.into_iter(),
        }
    }

    /// Says once for each step that it is done.
    pub fn has_done_it(&self) -> bool {
        self.done.try_recv().is_ok_and(|line| {
            assert_eq!(line, "done");
            true
        })
    }

    /// To the next step, or to the end after the last one.
    pub fn go_on(&mut self) {
        self.waits.next().unwrap().close().unwrap();
    }

    pub fn has_ended(&mut self) -> bool {
        self.child.try_wait().unwrap().is_some()
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
