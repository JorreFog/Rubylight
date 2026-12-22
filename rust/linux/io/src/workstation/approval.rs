//! The prompt for a file or clipboard transfer out of a workstation.
use butterpollo_session::workstation::provider::approval::ApprovalRequest;

pub fn show(_request: ApprovalRequest) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}
