use super::ArchiveMemberRetrySpec;

pub(super) const MEMBER_RETRY: ArchiveMemberRetrySpec = ArchiveMemberRetrySpec {
    extension: ".pfs",
    format: "ArtemisAst",
    fixture_file: "fixture.pfs",
    member_name: |locator| {
        let (member, _) = locator.rsplit_once(":block:")?;
        member
            .to_ascii_lowercase()
            .ends_with(".ast")
            .then_some(member)
    },
};
