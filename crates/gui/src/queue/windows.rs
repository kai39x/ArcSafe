#![allow(unsafe_code)]

use super::Limits;
use anyhow::{Context, Result, ensure};
use std::{io, mem::size_of, os::windows::process::CommandExt, process::Command, ptr::null};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::{JobObjects::*, Threading::GetCurrentProcess},
};

pub(super) struct WorkerJob(HANDLE);

impl Drop for WorkerJob {
    fn drop(&mut self) {
        // SAFETY: this instance owns the job handle.
        unsafe { CloseHandle(self.0) };
    }
}

fn checked(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

impl WorkerJob {
    pub(super) fn apply(limits: Limits) -> Result<Option<Self>> {
        if limits.cpu_percent == 0 && limits.memory_mib == 0 {
            return Ok(None);
        }
        ensure!(limits.cpu_percent <= 100, "Invalid CPU limit");
        // SAFETY: default security and an unnamed job are requested.
        let handle = unsafe { CreateJobObjectW(null(), null()) };
        ensure!(
            !handle.is_null(),
            "Cannot create resource job: {}",
            io::Error::last_os_error()
        );
        let job = Self(handle);
        if limits.cpu_percent != 0 {
            let cpu = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
                ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                    | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 {
                    CpuRate: limits.cpu_percent * 100,
                },
            };
            // SAFETY: the job handle and correctly typed input live through the call.
            checked(unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectCpuRateControlInformation,
                    (&raw const cpu).cast(),
                    size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
                )
            })
            .context("Cannot enforce the CPU limit")?;
        }
        if limits.memory_mib != 0 {
            let mut memory = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            memory.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            memory.ProcessMemoryLimit = limits.memory_mib as usize * 1024 * 1024;
            // SAFETY: the job handle and correctly typed input live through the call.
            checked(unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    (&raw const memory).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            })
            .context("Cannot enforce the memory limit")?;
        }
        // SAFETY: both the owned job handle and current-process handle are valid.
        checked(unsafe { AssignProcessToJobObject(handle, GetCurrentProcess()) })
            .context("Cannot apply resource limits to the extraction worker")?;
        Ok(Some(job))
    }
}

pub(super) fn hidden(command: &mut Command) -> &mut Command {
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    command.creation_flags(CREATE_NO_WINDOW)
}

pub(super) fn shutdown() -> Result<()> {
    let windows =
        std::env::var_os("SystemRoot").context("Windows system directory is unavailable")?;
    let executable = std::path::PathBuf::from(windows)
        .join("System32")
        .join("shutdown.exe");
    ensure!(executable.is_absolute(), "Invalid Windows system directory");
    let mut command = Command::new(executable);
    let status = hidden(&mut command).args(["/s", "/t", "0"]).status()?;
    ensure!(
        status.success(),
        "Windows rejected the shutdown request ({status})"
    );
    Ok(())
}
