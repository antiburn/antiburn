use super::*;
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE,
    Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
    DACL_SECURITY_INFORMATION, EqualSid, GetAce, OWNER_SECURITY_INFORMATION,
};

#[tokio::test]
async fn only_the_owner_can_connect_and_a_second_broker_cannot_take_the_name() {
    let directory = tempfile::tempdir().unwrap();
    let mut listener = Listener::bind(directory.path()).unwrap();
    assert!(Listener::bind(directory.path()).is_err());
    let client = test_client(directory.path());
    let server = listener.accept().await.unwrap().unwrap();
    assert!(Listener::bind(directory.path()).is_err());

    let mut owner = null_mut();
    let mut acl = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: GetSecurityInfo returns a descriptor that owns the SID and ACL.
    // Check the entry count and type before reading the allowed SID.
    unsafe {
        assert_eq!(
            GetSecurityInfo(
                client.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut acl,
                null_mut(),
                &mut descriptor,
            ),
            0
        );
        assert!(!owner.is_null() && !acl.is_null());
        assert_eq!((*acl).AceCount, 1);
        let mut entry = null_mut();
        assert_ne!(GetAce(acl, 0, &mut entry), 0);
        let allowed = entry.cast::<ACCESS_ALLOWED_ACE>();
        assert_eq!((*allowed).Header.AceType, 0);
        assert_ne!(EqualSid(owner, (&raw mut (*allowed).SidStart).cast()), 0);
        LocalFree(descriptor);
    }

    // The live process must match the expected user even after the ACL check.
    listener.user = "S-1-0-0".into();
    assert!(!listener.same_user_client(&server));
}
