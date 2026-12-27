//! What a read-only cluster lets through. Every request passes here, so an
//! action that forgets to ask still changes nothing.

use http::Method;

/// The refusal, as the user sees it.
pub const READ_ONLY: &str = "read-only: nothing in the cluster is changed";

/// Whether the request may change something; what isn't known to be harmless
/// counts as a change.
pub fn is_change(method: &Method, path: &str) -> bool {
    if method == Method::POST {
        // Answered, not stored.
        return path != "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews";
    }
    if method != Method::GET {
        return true;
    }
    // Shells and proxied requests are opened with a GET.
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    matches!(
        parts.as_slice(),
        ["api", "v1", "namespaces", _, "pods", _, "exec" | "attach", ..]
            | ["api", "v1", "namespaces", _, "pods" | "services", _, "proxy", ..]
            | ["api", "v1", "nodes", _, "proxy", ..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_forwards_and_access_reviews_are_no_change() {
        for (method, path) in [
            (Method::GET, "/api/v1/namespaces/shop/pods"),
            (Method::GET, "/api/v1/namespaces/shop/pods/web/log"),
            (Method::GET, "/api/v1/namespaces/shop/pods/web/portforward"),
            // Pods and a namespace of these names.
            (Method::GET, "/api/v1/namespaces/shop/pods/exec"),
            (Method::GET, "/api/v1/namespaces/exec"),
            (Method::GET, "/api/v1/namespaces/pods/configmaps/exec"),
            (Method::POST, "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews"),
        ] {
            assert!(!is_change(&method, path), "{method} {path}");
        }
    }

    #[test]
    fn the_rest_is_one_a_shell_too() {
        for (method, path) in [
            (Method::POST, "/api/v1/namespaces/shop/pods"),
            (Method::PUT, "/api/v1/namespaces/shop/pods/web"),
            (Method::PATCH, "/api/v1/nodes/node-1"),
            (Method::DELETE, "/api/v1/namespaces/shop/pods/web"),
            (Method::POST, "/api/v1/namespaces/shop/pods/web/eviction"),
            // Opened with a GET.
            (Method::GET, "/api/v1/namespaces/shop/pods/web/exec"),
            (Method::GET, "/api/v1/namespaces/shop/pods/web/attach"),
            (Method::GET, "/api/v1/namespaces/shop/services/web/proxy/reset"),
            (Method::GET, "/api/v1/nodes/node-1/proxy/run"),
            (Method::POST, "/apis/x.io/v1/namespaces/a/selfsubjectaccessreviews"),
        ] {
            assert!(is_change(&method, path), "{method} {path}");
        }
    }
}
