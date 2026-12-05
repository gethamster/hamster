// Public keys and synthetic expired tokens; no private signing material.
pub(super) const RSA_TOKENS: &str = r#"[
  {
    "bits": 2048,
    "algorithm": "RS256",
    "key": {
      "kty": "RSA",
      "use": "sig",
      "kid": "rsa-2048",
      "n": "v6yBE6sF1DcP8RcLe0gx74-5loTdowMtjpm7lwA20Ahheodqgi2ojCk6zL5itFiclyLICZQUJAuY1i9YNRw0ZSPUK3E75wCpg8yPzCrOO46F1mxZb9r1TpmCaoi6c1su60J1mXM6iqhOdpTJn1ESvVKIdIlztFHZTfNuoruQrdRLsupmk6iecfyOWOACpMYamhTxW2lswCdPntUHKlcbmf7Y6TF79TxAsmtj15caXvqWKDmi-wr3O5xgwCeXwvxwnUyTprbA9SgCqwtaKIxD66L1IQ-Q-SuoQF-xUtM7uAJMsfOPoZDn5vxzZSWSzDXGcjSKAh1HJsiLSWECd_1Akw",
      "e": "AQAB",
      "alg": "RS256"
    },
    "token": "eyJhbGciOiJSUzI1NiIsImtpZCI6InJzYS0yMDQ4In0.eyJpc3MiOiJodHRwczovL2lkZW50aXR5LmV4YW1wbGUiLCJzdWIiOiJhZ2VudC0xMjMiLCJhdWQiOiJzeXN0ZW0iLCJpYXQiOjEwMDAsImV4cCI6MTA2MCwianRpIjoib3BlcmF0aW9uLTEiLCJncmFudF9pZCI6ImdyYW50LTEifQ.MgilboTpuCrCd3Vf6ktsqMhQa-1M8pF-NlapiJxRSQJhqiVZYHlsSm18U9cbMsDTcOjVXErLBJW4xj7tc5y_iYiM_t_36hBNuqP5frGsqhlu062Wzcvwr8oGOwR3sW3DRv1bGFzNc87uPYRc3XJjj8amMu5dw9lRGwgpRK6IUK2VSF67UYghXBLsG0_8TPaQ9EvmLCTYKntZn0EHftD2mxkuLVztN8yQPV8xv-lHgwc2B-7gm6CFd_FM6PeMm063GFKNIEiKNcpqktLRAX9XDw8qqMLAXHsKPrgT-OJl_Rm9X3YuW452arIWk8Sxx37WDX8XAtIxNy9Cd5tBMZfjGQ"
  },
  {
    "bits": 3072,
    "algorithm": "RS256",
    "key": {
      "kty": "RSA",
      "use": "sig",
      "kid": "rsa-3072",
      "n": "x3SUi35xDYoVwyiS4TSRptm65bxJPyiU8h67EcLdhcwxmcVpzNp2MeFkkd5l6mB15CQHDEgIsLKqAcRePQDr7mdKfOUDHk_jdxMHmEzqBAmnP18lGCzl0BYPB5kgHm1wOMv_KR4tYL1jJ5A2FR9U3hloTty8aK7KAaZGBkixwkVnnBCR8Qbo-b-HsuyC5FAYnrr4xZc0Wqh6WZxP0DNSHkHVd43IxPjkCKWdAp3OFDJbOfd-uoncdBggtiOgxNu6akilA_jpFJDeYV1P9ysV61i0Nw-6DhrPJwYUoZkceLEroELC2FeNPD9b3A01T_6WcjBRmebNH48nhLAWtd1_t5lekjBGljEoh1uYIYNL1YrTyJcR0CEIQEgMKx7riEFSefv3UUv2tX75OUgGDkgpMvysjhWiP6dQE1LVZ0bQgU0g4SizAj39xsqiyp1TPGJfzQXDx56LPvGNAz-LgJ5Isb4Ek9VRGtXMFHw2hc3N6pfzCSo4Zm-lw1Sl-M2TI5Pt",
      "e": "AQAB",
      "alg": "RS256"
    },
    "token": "eyJhbGciOiJSUzI1NiIsImtpZCI6InJzYS0zMDcyIn0.eyJpc3MiOiJodHRwczovL2lkZW50aXR5LmV4YW1wbGUiLCJzdWIiOiJhZ2VudC0xMjMiLCJhdWQiOiJzeXN0ZW0iLCJpYXQiOjEwMDAsImV4cCI6MTA2MCwianRpIjoib3BlcmF0aW9uLTEiLCJncmFudF9pZCI6ImdyYW50LTEifQ.pz5qsHgQb74BrBU1qEP6wQt_HBdCm3PJLSUEMflIGt8_PPz4WjFtTGln4S3dDSsjMRTMC8Bg1e97R1UUhGFQ_VECT9lfoeFWPmuS4p66o2E9cda-ouReHSt9P4irQGt7sW9XSajas9cjk7XeV6r_04SEih4IqJEccumLCVGl2CESZyd32tEFTO2VWFLHnrwp-932s5RXJSuvdzUL2sGwdjWlHRUwMImdEMuPWLhYk2E4ngUkTT6j0tHNvByITk4bnFtNCON95nppSz-J4aJUmaD74LrnnKztSqmwMrou93TAMCU06g_E9eBP-6afmZ3QLrxIRbeWGnp5DrfeMd9MmVnA8jAE1t1Jo9bchsiZ6iPhcDYPf8jpIZ1XDqfsakII3wpdOw4B2i61VuLBtv-ZRR8bR4sdnVYi_IZxEy1Yl027kWzLik7Q_hepqpX-wITYE5iZz7x6mohMkYxHUiDPqRo00BtNBWyOkRbFO07ZDrnev2LgOq597gRxCT7Nnivc"
  },
  {
    "bits": 3072,
    "algorithm": "RS384",
    "key": {
      "kty": "RSA",
      "use": "sig",
      "kid": "rsa-3072",
      "n": "x3SUi35xDYoVwyiS4TSRptm65bxJPyiU8h67EcLdhcwxmcVpzNp2MeFkkd5l6mB15CQHDEgIsLKqAcRePQDr7mdKfOUDHk_jdxMHmEzqBAmnP18lGCzl0BYPB5kgHm1wOMv_KR4tYL1jJ5A2FR9U3hloTty8aK7KAaZGBkixwkVnnBCR8Qbo-b-HsuyC5FAYnrr4xZc0Wqh6WZxP0DNSHkHVd43IxPjkCKWdAp3OFDJbOfd-uoncdBggtiOgxNu6akilA_jpFJDeYV1P9ysV61i0Nw-6DhrPJwYUoZkceLEroELC2FeNPD9b3A01T_6WcjBRmebNH48nhLAWtd1_t5lekjBGljEoh1uYIYNL1YrTyJcR0CEIQEgMKx7riEFSefv3UUv2tX75OUgGDkgpMvysjhWiP6dQE1LVZ0bQgU0g4SizAj39xsqiyp1TPGJfzQXDx56LPvGNAz-LgJ5Isb4Ek9VRGtXMFHw2hc3N6pfzCSo4Zm-lw1Sl-M2TI5Pt",
      "e": "AQAB",
      "alg": "RS384"
    },
    "token": "eyJhbGciOiJSUzM4NCIsImtpZCI6InJzYS0zMDcyIn0.eyJpc3MiOiJodHRwczovL2lkZW50aXR5LmV4YW1wbGUiLCJzdWIiOiJhZ2VudC0xMjMiLCJhdWQiOiJzeXN0ZW0iLCJpYXQiOjEwMDAsImV4cCI6MTA2MCwianRpIjoib3BlcmF0aW9uLTEiLCJncmFudF9pZCI6ImdyYW50LTEifQ.UhHyRwO8vJ4bPf9GHFvT7_rqixuTFqI_KqOThN1xCKHp1S9F64K9Vwho-unMnPibt1c5dTJZ2hVT_It50Yu4PNweTPdKMilAy7ptobWktTWbbcg-tLSz1oYKRVlYykDRwRpMU-cSXiS3updDH_lvdvVP2v4Tfs48xSByY7yoJXh7zoT534r0mWqaN2-TwPeh_HmPA3ZwWPeqz5tYihkW2Gco6Jsq5H46P2fPSxgwyz1vasStzMQXAd6IIY3IVX9OIiqNzjKF8OMWK-SYLIcBL9tBDjy-HzJ2SFDAY6e0D80LM8x1lqFEhcJxo5v12Rd1OtPMNBX4o0CgxXzRiABYtKQJGYrDa5h4VE9cQwsC7jlQHIctVhY4dCLPXrjYf1NOoK6jNtpX5LExseQbijFzBr-nFPXkRSfSgFYK4vtONLmjD_zRZT-P-7yJ-Yca1ek4IefLocsqbiyuDFjbgtK4EB3THvzG4MSCMpxQQUbhjx7CyGpUBXfz-VkuEK73gPMF"
  },
  {
    "bits": 3072,
    "algorithm": "RS512",
    "key": {
      "kty": "RSA",
      "use": "sig",
      "kid": "rsa-3072",
      "n": "x3SUi35xDYoVwyiS4TSRptm65bxJPyiU8h67EcLdhcwxmcVpzNp2MeFkkd5l6mB15CQHDEgIsLKqAcRePQDr7mdKfOUDHk_jdxMHmEzqBAmnP18lGCzl0BYPB5kgHm1wOMv_KR4tYL1jJ5A2FR9U3hloTty8aK7KAaZGBkixwkVnnBCR8Qbo-b-HsuyC5FAYnrr4xZc0Wqh6WZxP0DNSHkHVd43IxPjkCKWdAp3OFDJbOfd-uoncdBggtiOgxNu6akilA_jpFJDeYV1P9ysV61i0Nw-6DhrPJwYUoZkceLEroELC2FeNPD9b3A01T_6WcjBRmebNH48nhLAWtd1_t5lekjBGljEoh1uYIYNL1YrTyJcR0CEIQEgMKx7riEFSefv3UUv2tX75OUgGDkgpMvysjhWiP6dQE1LVZ0bQgU0g4SizAj39xsqiyp1TPGJfzQXDx56LPvGNAz-LgJ5Isb4Ek9VRGtXMFHw2hc3N6pfzCSo4Zm-lw1Sl-M2TI5Pt",
      "e": "AQAB",
      "alg": "RS512"
    },
    "token": "eyJhbGciOiJSUzUxMiIsImtpZCI6InJzYS0zMDcyIn0.eyJpc3MiOiJodHRwczovL2lkZW50aXR5LmV4YW1wbGUiLCJzdWIiOiJhZ2VudC0xMjMiLCJhdWQiOiJzeXN0ZW0iLCJpYXQiOjEwMDAsImV4cCI6MTA2MCwianRpIjoib3BlcmF0aW9uLTEiLCJncmFudF9pZCI6ImdyYW50LTEifQ.Vf0peO_ItAffqlmjGjoC3MSgH1K0A72o5FM46XS-DGMa1cn3kPjgI42iwFwN3_c7_9oDtFzUEEYv616c3PZr_WVT-9ydwFsSsJP2z21ogCl5qYYUP7J7XAnEyOz4JXVk7-JTmUC_QexEo_IID8P4zzRRlys1vDZrlkSEsTwNeS_MHu7fUE6rYucNZvhz4SAJqFgEDELq_3pmAw-5LIzlXpSU-PD-cHf4InpohoKWiBEDKOirChsyYlQueXCmDd8UQ8XmSw0y-k4Q0CHZuirXwkYlIQpPNnjuGxozQxNu9-psMneVNECAwWziEnX6QqrAkq3I89QkowoAJhsGLib5MEIRCht_VzpiNc6A5gVizdUEf6b5Wa4eGgmP67taFzvMOXgRhMNUWMLvLEtT9gds0xUsYCCx10U3H9I9-X6ZTDkpY_Po8vuKP0g92v0UU8MXFgy1sm1e_e54VeHSxcPv-wP_3eFfXV_nr45Z3wmNjRJwc5EeulV5euPPYyg0ct2T"
  },
  {
    "bits": 4096,
    "algorithm": "RS256",
    "key": {
      "kty": "RSA",
      "use": "sig",
      "kid": "rsa-4096",
      "n": "jarY7CDzdEZadxcFrvsNcsJyRkYU5npx5nNqpnchLocMEMzj8KTLmyb5JcvjANqfzK9Y1JSXCi6sSTAm0mmK_WeVNzFidIZulvpz6OsG1r-VtqYSrWAvvnViYYCFa98VAjXtDMUQvoG_AWC5Ovo1hFy3BSenww5fWeKEU8G3n3qNeLEL3eFSaIDnSsYQ4El6SmjdrzcfebSiOMLA_A4p38zTg3b8TWU8ZyHdCAGDNDobRan9vo_DpuTJ3IYwwlwvnrKTWER2PjiVEnw_HHOhQuthj1PVW7kUJqoY1sR7qO0Sfr-FfKw6RK_u3Mtqt5a2RuPuYpffnjNP6FRsPO4RMPZ0D-h6k5ekUjEoguw91NGG_GOHKMPuBVNTsXDEZz6DvZHsskhcsBMAUXijSNRWUbfQGjZFYlSUak9XtCav_8mzcOi-8B9y8Fn9LPnUX49DGrrE4B_6pLVWBgC1-R1XnOIHBp5V5BaUd6lq7asNm1VKEEKPOd1mHsHVVxixl6gOGRVnxa9mMzPM_Vxr_rdK6F_aLrbbS1rycRXGOHbqgd48_cM8HqOJ6qqt2hOa9T5W9LKZvkZ8TLLF-26lsFTdtfOMuwxvbcRcTQh56U9qnkW0WYKeT-TKWCufyB_7FlCpQcfPNtsZ4W16I8CHhgE7j-XOtS2NYg8zgcm3qFupH3s",
      "e": "AQAB",
      "alg": "RS256"
    },
    "token": "eyJhbGciOiJSUzI1NiIsImtpZCI6InJzYS00MDk2In0.eyJpc3MiOiJodHRwczovL2lkZW50aXR5LmV4YW1wbGUiLCJzdWIiOiJhZ2VudC0xMjMiLCJhdWQiOiJzeXN0ZW0iLCJpYXQiOjEwMDAsImV4cCI6MTA2MCwianRpIjoib3BlcmF0aW9uLTEiLCJncmFudF9pZCI6ImdyYW50LTEifQ.IqjUD2JfvRlu3LSEs6ugwq_ffoN6pejg8SbgDyB3Hc17Atv3VYpxm3eIdMF9BZPtA2pU70Xhg0N6ZvWcs7nkD1GGtYs9dh2OXCzCIHeCWnSWebEsDOjS8MOC2zwV8DZow-yrZdVUaHCp_iKgPSjfM-i61s3ty_h_dprsMRaIM2XRNE5qeThfN6G9IxanwF18TrgVr37UmMnGoQJsnYQOlOrMn7Yk9XNRS2_88XXI8nOD8WmmCdL-IBUy2k9cHzVsxy_XxowNhyNvD28py7n3SkGgqD2EL5TVn8_QSZo9Z2mCHr_gjIiu0k2drOtGdkMiIZ-ZN4tOdzJN3UWE7EwaGbXuM7lunf8mn0unR1uXHECaJhbW4-wtA1uCPQgosXRLXg4xzZBnMyjUQxIEy3I3g7RuZDKN-pWdHkyIoufag74FRJWzJC_MFeg7a9dwLT9PzJ3avn6X5xJpAi3G7X4RvRYrhy_O-GWsFQ1Tqzy6rzQTSQ2YRFDHPryRUhCWIe_Kh4-YbZf6STDKyDA29YcqpIw44sERhbrH8Wma3JpNcakK-n0MXqzH5JegEligbYDatWgmU-roiAoET9pgtQuzwzgfL-pfgN3_Tt5v8f7WLcvF2ptp8pQnfp9c-uH7fqGZRjeXPpPG8YmjCgA9bipluFwleJcw2Qn7ANHqbLj1dmQ"
  }
]
"#;
