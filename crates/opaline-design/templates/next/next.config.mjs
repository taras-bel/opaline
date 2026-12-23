/** @type {import('next').NextConfig} */
const nextConfig = {
  // The API proxy only matters when an external backend rides along
  // (Hono/Express); app/ route handlers answer /api without it.
  async rewrites() {
    return [{ source: "/api/:path*", destination: "http://127.0.0.1:{{API_PORT}}/api/:path*" }];
  },
};

export default nextConfig;
