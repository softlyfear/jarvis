use std::{io, process::ExitStatus};

pub(super) fn report_failure(wait: io::Result<ExitStatus>, fail: impl FnOnce(String)) {
    match wait {
        Ok(status) if status.success() => {}
        Ok(status) => fail(format!(
            "установщик завершился с ошибкой ({status}); см. update-install.log"
        )),
        Err(error) => fail(format!(
            "не удалось дождаться завершения установщика: {error}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;

    #[test]
    fn successful_install_does_not_report_failure() {
        report_failure(Ok(ExitStatus::from_raw(0)), |_| {
            panic!("unexpected failure")
        });
    }

    #[test]
    fn unsuccessful_install_reports_the_log_path() {
        #[cfg(unix)]
        let status = ExitStatus::from_raw(5 << 8);
        #[cfg(windows)]
        let status = ExitStatus::from_raw(5);
        let mut error = None;
        report_failure(Ok(status), |message| error = Some(message));
        let error = error.expect("nonzero exit must report a failure");
        assert!(error.contains('5'));
        assert!(error.contains("update-install.log"));
    }

    #[test]
    fn wait_error_reports_a_failure() {
        let mut error = None;
        report_failure(Err(io::Error::other("test error")), |message| {
            error = Some(message)
        });
        assert!(error
            .expect("wait error must report a failure")
            .contains("test error"));
    }
}
